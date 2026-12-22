//! ohm's Kubernetes device plugin, `device-plugin/` of the kit, in a lab:
//! built and pushed as an image, and run as a DaemonSet that `[device-plugin]`
//! configures. While the chip or its driver is swapped, its devices are
//! unhealthy, so the kubelet admits no pod to one.

use crate::agent::Agent;
use crate::image;
use anyhow::{Context, Result, bail};
use ohm_build::{DevicePluginTable, Kit};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

const NAME: &str = "ohm-device-plugin";

/// The plugin's control socket, in the guest.
const CONTROL: &str = "/run/ohm-device-plugin/control.sock";

/// How long the node has to show the devices again.
const SHOWN: Duration = Duration::from_secs(30);

/// The plugin's source, `device-plugin/` of `kit`.
pub(crate) fn source(kit: &Kit) -> PathBuf {
    kit.root.join("device-plugin")
}

/// Builds the plugin's image, and pushes it to `registry`; returns its ID.
pub(crate) fn build(kit: &Kit, registry: &str) -> Result<String> {
    let dir = source(kit);
    image::build(registry, NAME, &dir.join("Dockerfile"), &dir)
}

/// The DaemonSet that runs image `id` as `table` says, on each node.
pub(crate) fn manifest(table: &DevicePluginTable, id: &str) -> String {
    let image = format!("{}/{NAME}", ohm_toolchain::REGISTRY);
    let (resource, devices) = (&table.resource, &table.devices);
    // The image's ID, in the pods' template, starts them again on each new
    // build of the same tag.
    format!(
        "apiVersion: apps/v1
kind: DaemonSet
metadata: {{name: {NAME}, namespace: kube-system}}
spec:
  selector: {{matchLabels: {{app: {NAME}}}}}
  template:
    metadata:
      labels: {{app: {NAME}}}
      annotations: {{ohm/image: \"{id}\"}}
    spec:
      priorityClassName: system-node-critical
      containers:
        - name: plugin
          image: {image}
          imagePullPolicy: Always
          args: [\"--resource={resource}\", \"--devices={devices}\", \"--control={CONTROL}\"]
          volumeMounts:
            - {{name: plugins, mountPath: /var/lib/kubelet/device-plugins}}
            - {{name: dev, mountPath: /host/dev, readOnly: true}}
            - {{name: control, mountPath: /run/ohm-device-plugin}}
      volumes:
        - {{name: plugins, hostPath: {{path: /var/lib/kubelet/device-plugins}}}}
        - {{name: dev, hostPath: {{path: /dev}}}}
        - {{name: control, hostPath: {{path: /run/ohm-device-plugin, type: DirectoryOrCreate}}}}
"
    )
}

/// Installs `manifest` in the lab, and waits until its plugin runs.
pub(crate) fn install(agent: &Agent, manifest: &str) -> Result<()> {
    let path = format!("/var/lib/ohm/{NAME}.yaml");
    agent.put(&path, 0o644, manifest.as_bytes())?;
    agent.run(&format!(
        "kubectl apply --filename {path} > /dev/null && \
         kubectl rollout status --namespace kube-system daemonset/{NAME} --timeout 120s > /dev/null"
    ))?;
    Ok(())
}

/// Marks the devices healthy or not; returns how many there are.
pub(crate) fn set_healthy(agent: &Agent, healthy: bool) -> Result<u32> {
    let path = if healthy { "healthy" } else { "unhealthy" };
    let n = agent
        .run(&format!(
            "curl --fail --silent --show-error --request POST \
             --unix-socket {CONTROL} http://plugin/{path}"
        ))
        .context("the device plugin")?;
    Ok(n.trim().parse()?)
}

/// Waits until the node offers `n` of `resource`, as the scheduler sees it.
pub(crate) fn wait_shown(agent: &Agent, resource: &str, n: u32) -> Result<()> {
    let key = resource.replace('.', "\\.");
    let deadline = Instant::now() + SHOWN;
    loop {
        let shown = agent.run(&format!(
            "kubectl get nodes --output jsonpath='{{.items[0].status.allocatable.{key}}}'"
        ))?;
        if shown.trim().parse::<u32>().is_ok_and(|s| s >= n) {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("the node did not offer {n} {resource}");
        }
        thread::sleep(Duration::from_millis(100));
    }
}
