//! What a guest has of the chips: over omega-vmm's guest image, an overlay,
//! a cpio archive the guest unpacks over its own, with `ohm-guest`, the
//! agent `ohm dev` talks to, and kernel modules that load after the
//! image's own; on Ubuntu's cloud image, cloud-init's configuration, with
//! Kubernetes if the chip has images.

use crate::{ToolchainError, io};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Starts `ohm-guest dev`, which loads the drivers `ohm dev` sends and
/// removes the devices it swaps.
const AGENT: &str = "#!/bin/sh\nohm-guest dev </dev/null >/dev/null 2>&1 &\n";

/// The name of the registry on the host in a guest's image names.
pub const REGISTRY: &str = "ohm.local";

/// The guest's port, and the host's vsock port, of the registry.
pub const REGISTRY_PORT: u16 = 5000;

/// cloud-init's configuration of a guest on Ubuntu's cloud image.
///
/// It quiets systemd's status on the console, which would write over the
/// script's lines; mounts its seed disk at `/run/e2e`, installs the seed disk's
/// packages and loads its drivers; with `kubernetes`, starts a one-node
/// Kubernetes, k3s from the seed disk, and waits until it takes pods; then
/// once udev has settled runs `script`, with the console for its input and
/// output and the seed disk in its `PATH`, and powers off.
///
/// k3s's containerd keeps its images on the disk labelled `ohm-images`,
/// which lasts from boot to boot, and pulls those of [`REGISTRY`] through
/// `ohm-guest registry`, which forwards the guest's [`REGISTRY_PORT`] over
/// vsock to the host's, as do k3s's own pods, its DNS server's among them,
/// from `ohm.local/rancher`. `kubectl` and `helm` are in the `PATH`.
#[must_use]
pub fn cloud_config(script: &str, kubernetes: bool) -> String {
    let k3s = if kubernetes { K3S } else { "" };
    let script = format!("{k3s}{script}");
    let script = script.lines().collect::<Vec<_>>().join("\n    ");
    format!(
        r#"#cloud-config
runcmd:
  - |
    exec > /dev/ttyS0 2>&1 < /dev/ttyS0
    kill -RTMIN+21 1
    mkdir -p /run/e2e
    mount -o ro /dev/disk/by-label/cidata /run/e2e
    dpkg --install /run/e2e/*.deb > /dev/null
    for ko in /run/e2e/*.ko; do insmod "$ko"; done
    udevadm settle
    export PATH=/run/e2e:$PATH
    {script}
  - systemctl poweroff --force
"#
    )
}

/// Starts k3s. It wants a default route, which a guest with no network
/// lacks: a dummy interface has one, and the node's address, QEMU's user
/// networking's.
const K3S: &str = r#"ip link add ohm0 type dummy
ip address add 10.0.2.15/24 dev ohm0
ip link set ohm0 up
ip route add default dev ohm0
mkdir -p /var/lib/rancher/k3s/agent/containerd /etc/rancher/k3s
mount LABEL=ohm-images /var/lib/rancher/k3s/agent/containerd
printf 'mirrors:
  ohm.local:
    endpoint: ["http://127.0.0.1:5000"]
' > /etc/rancher/k3s/registries.yaml
ohm-guest registry < /dev/null > /var/log/ohm-registry.log 2>&1 &
ln -s /run/e2e/k3s /usr/local/bin/kubectl
export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
k3s server --node-ip 10.0.2.15 --flannel-iface ohm0 --system-default-registry ohm.local \
  --disable traefik,servicelb,metrics-server,local-storage \
  --disable-helm-controller --disable-network-policy < /dev/null > /var/log/k3s.log 2>&1 &
until kubectl get serviceaccount default > /dev/null 2>&1; do sleep 1; done
until kubectl get node | grep -q ' Ready'; do sleep 1; done
until kubectl -n kube-system rollout status deployment/coredns > /dev/null 2>&1; do sleep 1; done
"#;

/// Writes the overlay to `out`: `ohm_guest`, `modules`, and `files` in
/// `/bin`.
pub fn overlay(
    out: &Path,
    ohm_guest: &Path,
    modules: &[PathBuf],
    files: &[PathBuf],
) -> Result<(), ToolchainError> {
    let mut cpio = Cpio::default();
    for dir in ["bin", "lib", "lib/modules", "etc", "etc/init.d"] {
        cpio.entry(dir, 0o040_755, &[]);
    }
    cpio.entry("bin/ohm-guest", 0o100_755, &read(ohm_guest)?);
    for module in modules {
        let name = module.file_name().unwrap_or_default().to_string_lossy();
        cpio.entry(&format!("lib/modules/{name}"), 0o100_644, &read(module)?);
    }
    for file in files {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        cpio.entry(&format!("bin/{name}"), 0o100_755, &read(file)?);
    }
    cpio.entry("etc/init.d/ohm-dev", 0o100_755, AGENT.as_bytes());
    let bytes = cpio.finish();
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir).map_err(io(dir))?;
    }
    if fs::read(out).is_ok_and(|have| have == bytes) {
        return Ok(());
    }
    fs::write(out, bytes).map_err(io(out))
}

fn read(path: &Path) -> Result<Vec<u8>, ToolchainError> {
    fs::read(path).map_err(io(path))
}

/// An archive in the "new ASCII" cpio format the kernel unpacks.
#[derive(Default)]
struct Cpio {
    bytes: Vec<u8>,
    inode: u32,
}

impl Cpio {
    fn entry(&mut self, name: &str, mode: u32, data: &[u8]) {
        self.inode += 1;
        let fields = [
            self.inode,
            mode,
            0,
            0,
            1,
            0,
            u32::try_from(data.len()).expect("a file under 4 GiB"),
            0,
            0,
            0,
            0,
            u32::try_from(name.len() + 1).expect("a short name"),
            0,
        ];
        self.bytes.extend_from_slice(b"070701");
        for field in fields {
            write!(self.bytes, "{field:08x}").expect("writing to a Vec");
        }
        self.bytes.extend_from_slice(name.as_bytes());
        self.bytes.push(0);
        self.pad();
        self.bytes.extend_from_slice(data);
        self.pad();
    }

    fn pad(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.entry("TRAILER!!!", 0, &[]);
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::Cpio;

    #[test]
    fn entries_are_newc_and_aligned() {
        let mut cpio = Cpio::default();
        cpio.entry("bin", 0o040_755, &[]);
        cpio.entry("bin/x", 0o100_755, b"hello");
        let bytes = cpio.finish();
        assert!(bytes.starts_with(b"070701"));
        assert_eq!(bytes.len() % 4, 0);
        // The header, 110 bytes, and "bin\0", padded to 4 bytes.
        let second = (110 + "bin\0".len()).next_multiple_of(4);
        assert_eq!(&bytes[second..second + 6], b"070701");
        // Its size, then its name's, in the 7th and 12th fields.
        assert_eq!(&bytes[second + 6 + 6 * 8..second + 6 + 7 * 8], b"00000005");
        assert_eq!(
            &bytes[second + 6 + 11 * 8..second + 6 + 12 * 8],
            b"00000006"
        );
        let trailer = b"TRAILER!!!\0";
        assert!(bytes.windows(trailer.len()).any(|w| w == trailer));
    }
}
