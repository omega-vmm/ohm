//! Kubernetes in a lab, through its agent: kubectl in the guest, its JSON
//! read here.

use crate::agent::Agent;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::io::Cursor;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

/// How long pods have to be ready, after a boot or a swap.
pub(crate) const READY: Duration = Duration::from_mins(3);

/// A pod, as much of it as ohm looks at.
#[derive(Debug)]
pub(crate) struct Pod {
    pub(crate) namespace: String,
    pub(crate) name: String,
    /// When it was made: RFC 3339, in UTC, to the second.
    created: String,
    /// When it last became Ready, if it is.
    ready: Option<String>,
    /// It has ended, and runs no more.
    ended: bool,
    /// Something, as a `ReplicaSet`, starts another if it goes.
    controlled: bool,
    /// It is the cluster's DNS server.
    dns: bool,
    /// Its containers: each one's name and image.
    containers: Vec<(String, String)>,
    /// The resources its containers ask for, as `tensor0.dev/matmul`.
    asks: Vec<String>,
}

impl Pod {
    fn of(pod: &Value) -> Self {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let meta = &pod["metadata"];
        let status = &pod["status"];
        let conditions = status["conditions"].as_array().into_iter().flatten();
        let ready = conditions
            .filter(|c| c["type"] == "Ready" && c["status"] == "True")
            .find_map(|c| c["lastTransitionTime"].as_str().map(str::to_owned));
        let containers = pod["spec"]["containers"].as_array().into_iter().flatten();
        let asks = containers.clone().flat_map(|c| {
            let limits = c["resources"]["limits"].as_object().into_iter().flatten();
            limits.map(|(name, _)| name.clone())
        });
        Self {
            namespace: text(&meta["namespace"]),
            name: text(&meta["name"]),
            created: text(&meta["creationTimestamp"]),
            ready,
            ended: matches!(status["phase"].as_str(), Some("Succeeded" | "Failed")),
            controlled: meta["ownerReferences"]
                .as_array()
                .is_some_and(|o| !o.is_empty()),
            dns: meta["labels"]["k8s-app"] == "kube-dns",
            containers: containers
                .map(|c| (text(&c["name"]), text(&c["image"])))
                .collect(),
            asks: asks.collect(),
        }
    }

    /// Whether it is Ready, and has been since `since`.
    fn up_since(&self, since: &str) -> bool {
        self.ready.as_deref().is_some_and(|t| t >= since)
    }

    /// The names of its containers that run image `repository`, whatever
    /// its tag or digest.
    fn running(&self, repository: &str) -> impl Iterator<Item = &str> {
        let repository = repository.to_owned();
        (self.containers.iter())
            .filter(move |(_, image)| self::repository(image) == repository)
            .map(|(name, _)| name.as_str())
    }
}

/// `image` but for its tag or digest.
fn repository(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or(image);
    match image.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => repository,
        _ => image,
    }
}

/// The lab's pods, or none while Kubernetes is starting.
pub(crate) fn pods(agent: &Agent) -> Result<Vec<Pod>> {
    let Ok(out) = agent.run("kubectl get pods --all-namespaces --output json 2> /dev/null") else {
        return Ok(Vec::new());
    };
    let pods: Value = serde_json::from_str(&out)?;
    let pods = pods["items"].as_array().context("the lab's pods")?;
    Ok(pods.iter().map(Pod::of).collect())
}

/// The guest's time: RFC 3339, in UTC, to the second, as Kubernetes's.
pub(crate) fn now(agent: &Agent) -> Result<String> {
    Ok(agent.run("date --utc +%FT%TZ")?.trim().to_owned())
}

/// When the guest booted, as `now`.
pub(crate) fn boot(agent: &Agent) -> Result<String> {
    let out =
        agent.run("date --utc --date @$(( $(date +%s) - $(cut -d. -f1 /proc/uptime) )) +%FT%TZ")?;
    Ok(out.trim().to_owned())
}

/// Waits until Kubernetes takes pods: its DNS server is Ready since `boot`.
/// The pods' state outlasts a boot, so a pod Ready since before it has yet
/// to start again.
pub(crate) fn wait_up(agent: &Agent, boot: &str) -> Result<()> {
    wait(agent, |pods| pods.iter().any(|p| p.dns && p.up_since(boot)))
}

/// Waits until each of the lab's pods is Ready since `boot`, or has ended:
/// a pod that has ended runs no more, and its controller, if it has one,
/// starts another, as for those a power-off ended.
pub(crate) fn wait_ready(agent: &Agent, boot: &str) -> Result<()> {
    wait(agent, |pods| {
        pods.iter().any(|p| p.dns && p.up_since(boot))
            && pods.iter().all(|p| p.ended || p.up_since(boot))
    })
}

/// Waits until `ready` takes the lab's pods.
fn wait(agent: &Agent, ready: impl Fn(&[Pod]) -> bool) -> Result<()> {
    let deadline = Instant::now() + READY;
    loop {
        if ready(&pods(agent)?) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "the lab's pods are not ready:\n{}",
            agent
                .run("kubectl get pods --all-namespaces --output wide")
                .unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(250));
    }
}

/// Deletes the pods that have ended, as those a power-off ended or that a
/// device plugin turned away, whose controllers have started others.
pub(crate) fn sweep(agent: &Agent) -> Result<()> {
    agent.run(
        "kubectl delete pods --all-namespaces --field-selector status.phase=Succeeded; \
         kubectl delete pods --all-namespaces --field-selector status.phase=Failed",
    )?;
    Ok(())
}

/// The running pods that ask for `resource`: those holding a device.
pub(crate) fn holders(agent: &Agent, resource: &str) -> Result<Vec<Pod>> {
    let pods = pods(agent)?.into_iter();
    Ok(pods
        .filter(|p| !p.ended && p.asks.iter().any(|a| a == resource))
        .collect())
}

/// Marks the node unschedulable, or schedulable again.
pub(crate) fn cordon(agent: &Agent, cordoned: bool) -> Result<()> {
    let verb = if cordoned { "cordon" } else { "uncordon" };
    agent.run(&format!(
        "kubectl {verb} $(kubectl get nodes --output name)"
    ))?;
    Ok(())
}

/// Deletes `pods`, and waits until they are gone.
pub(crate) fn delete(agent: &Agent, pods: &[Pod]) -> Result<()> {
    let mut namespaces: Vec<&str> = pods.iter().map(|p| p.namespace.as_str()).collect();
    namespaces.sort_unstable();
    namespaces.dedup();
    for namespace in namespaces {
        let names = (pods.iter())
            .filter(|p| p.namespace == namespace)
            .map(|p| p.name.as_str());
        let names: Vec<&str> = names.collect();
        agent.run(&format!(
            "kubectl delete pod --namespace {namespace} --wait {}",
            names.join(" ")
        ))?;
    }
    Ok(())
}

/// Deletes the pods with a controller that run `repository` from before
/// `pushed`, when it was pushed anew, so that their controllers start
/// others, which pull it. Returns how many.
pub(crate) fn renew(agent: &Agent, repository: &str, pushed: &str) -> Result<usize> {
    let pods: Vec<Pod> = (pods(agent)?.into_iter())
        .filter(|p| !p.ended && p.controlled && p.created.as_str() < pushed)
        .filter(|p| p.running(repository).next().is_some())
        .collect();
    delete(agent, &pods)?;
    Ok(pods.len())
}

/// Copies `files`, each a path in a container and the file on the host,
/// into each running container of `repository` in a pod a controller runs,
/// then runs `run` in each, if given. Returns how many containers.
pub(crate) fn sync(
    agent: &Agent,
    repository: &str,
    files: &[(String, PathBuf)],
    run: Option<&str>,
) -> Result<usize> {
    let mut archive = tar::Builder::new(Vec::new());
    for (to, from) in files {
        archive
            .append_path_with_name(from, to.trim_start_matches('/'))
            .with_context(|| from.display().to_string())?;
    }
    let archive = archive.into_inner()?;
    let mut containers = 0;
    // A pod no controller runs, as a chart's test, runs to its end on what
    // it started with.
    for pod in pods(agent)?.iter().filter(|p| p.controlled && !p.ended) {
        for container in pod.running(repository) {
            let exec = format!(
                "kubectl exec --namespace {} {} --container {container}",
                pod.namespace, pod.name
            );
            let mut out = Vec::new();
            let input = Box::new(Cursor::new(archive.clone()));
            let status = agent.exec(&format!("{exec} -i -- tar -x -C /"), Some(input), &mut out)?;
            ensure!(
                status == 0,
                "copying into {}: {}",
                pod.name,
                String::from_utf8_lossy(&out).trim_end()
            );
            if let Some(run) = run {
                agent.run(&format!("{exec} -- sh -c {}", crate::lab::quote(run)))?;
            }
            containers += 1;
        }
    }
    Ok(containers)
}

#[cfg(test)]
mod tests {
    use super::repository;

    #[test]
    fn a_repository_is_an_image_but_its_tag() {
        assert_eq!(repository("ohm.local/tensor0:latest"), "ohm.local/tensor0");
        assert_eq!(
            repository("ohm.local/tensor0@sha256:ab"),
            "ohm.local/tensor0"
        );
        assert_eq!(repository("host:5000/x"), "host:5000/x");
        assert_eq!(repository("x"), "x");
    }
}
