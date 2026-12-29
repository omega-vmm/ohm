//! A lab's base disk: Ubuntu's cloud image with k3s, Helm and the services
//! of a lab installed, snapd gone and cloud-init's work done, so a lab
//! boots straight to Kubernetes. ohm bakes it once, by booting the cloud
//! image with cloud-init's configuration below, and keeps it in its cache,
//! named by a hash of what it is made of.
//!
//! The base has no ohm in it: a lab's `ohm-guest` comes on a disk of its
//! own, labelled `OHM`, so a new ohm needs no new base.

use crate::ui;
use anyhow::{Context, Result, ensure};
use ohm_build::Kit;
use ohm_cache::run;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A base disk, and the kernel and initrd a lab boots it with.
pub(crate) struct Base {
    pub(crate) disk: PathBuf,
    pub(crate) kernel: PathBuf,
    pub(crate) initrd: PathBuf,
}

/// The kernel's command line, in a lab and as it is baked. With no NIC,
/// nothing waits for the network, no getty takes the console, and systemd
/// keeps its status off it. `iommu.strict=1`, as in omega-vmm's guests.
pub(crate) const CMDLINE: &str = "console=ttyS0 root=LABEL=cloudimg-rootfs ro panic=-1 \
    iommu.strict=1 systemd.show_status=false \
    systemd.mask=systemd-networkd-wait-online.service systemd.mask=serial-getty@ttyS0.service";

/// The size of a base's disk, which its root file system grows to fill as
/// it is baked. Images are on a disk of their own.
const SIZE: u64 = 16 << 30;

/// Units of the cloud image a lab has no use for, masked.
const MASKED: &[&str] = &[
    "apt-daily.timer",
    "apt-daily-upgrade.timer",
    "apport.service",
    "fwupd-refresh.timer",
    "ModemManager.service",
    "motd-news.timer",
    "multipathd.service",
    "multipathd.socket",
    "polkit.service",
    "udisks2.service",
    "unattended-upgrades.service",
    "update-notifier-download.timer",
    "update-notifier-motd.timer",
];

/// cloud-init's configuration of the bake: k3s's, the network's and ohm's
/// files, then the script that installs and turns off what it says.
const BAKE: &str = r#"#cloud-config
write_files:
  - path: /etc/modules-load.d/ohm.conf
    content: |
      # A chip's checks drive it through VFIO, by iommufd.
      iommufd
      vfio-pci
  - path: /etc/systemd/network/10-ohm0.netdev
    content: |
      # k3s needs a default route, and a lab has no NIC.
      [NetDev]
      Name=ohm0
      Kind=dummy
  - path: /etc/systemd/network/10-ohm0.network
    content: |
      [Match]
      Name=ohm0
      [Network]
      Address=10.0.2.15/24
      ConfigureWithoutCarrier=yes
      [Route]
      Destination=0.0.0.0/0
  - path: /etc/rancher/k3s/config.yaml
    content: |
      node-ip: 10.0.2.15
      flannel-iface: ohm0
      system-default-registry: ohm.local
      disable: [traefik, servicelb, metrics-server, local-storage]
      disable-helm-controller: true
      disable-network-policy: true
  - path: /etc/rancher/k3s/registries.yaml
    content: |
      mirrors:
        ohm.local:
          endpoint: ["http://127.0.0.1:5000"]
  - path: /etc/systemd/system/k3s.service
    content: |
      [Unit]
      Description=k3s
      After=systemd-networkd.service ohm-registry.service
      [Service]
      Type=notify
      ExecStart=/usr/local/bin/k3s server
      KillMode=process
      Delegate=yes
      LimitNOFILE=1048576
      TasksMax=infinity
      Restart=always
      [Install]
      WantedBy=multi-user.target
  - path: /etc/systemd/system/ohm-agent.service
    content: |
      [Unit]
      Description=ohm's agent
      RequiresMountsFor=/run/ohm
      [Service]
      ExecStart=/run/ohm/ohm-guest agent
      Restart=always
      [Install]
      WantedBy=multi-user.target
  - path: /etc/systemd/system/ohm-registry.service
    content: |
      [Unit]
      Description=ohm's registry, from the host over vsock
      RequiresMountsFor=/run/ohm
      [Service]
      ExecStart=/run/ohm/ohm-guest registry
      Restart=always
      [Install]
      WantedBy=multi-user.target
runcmd:
  - |
    exec > /dev/ttyS0 2>&1
    set -e
    mkdir -p /run/seed
    mount -o ro LABEL=cidata /run/seed
    install -m 0755 /run/seed/k3s /run/seed/helm /usr/local/bin/
    DEBIAN_FRONTEND=noninteractive dpkg --install /run/seed/debs/*.deb > /dev/null
    ln -sf k3s /usr/local/bin/kubectl
    printf '%s\n' \
      'LABEL=OHM /run/ohm iso9660 ro,nofail,x-systemd.device-timeout=10s 0 0' \
      'LABEL=ohm-images /var/lib/rancher/k3s/agent/containerd ext4 nofail,x-systemd.device-timeout=10s 0 2' \
      >> /etc/fstab
    mkdir -p /run/ohm /var/lib/rancher/k3s/agent/containerd
    echo 'export KUBECONFIG=/etc/rancher/k3s/k3s.yaml PATH=$PATH:/opt/ohm/bin' > /etc/profile.d/ohm.sh
    systemctl disable --now snapd.service snapd.socket snapd.seeded.service > /dev/null 2>&1 || true
    DEBIAN_FRONTEND=noninteractive apt-get purge --yes --quiet snapd > /dev/null
    systemctl mask MASKED > /dev/null 2>&1
    systemctl enable k3s.service ohm-agent.service ohm-registry.service systemd-networkd.service > /dev/null 2>&1
    touch /etc/cloud/cloud-init.disabled
    sync
    echo "ohm: baked"
    poweroff --force
"#;

/// The base of `kit`'s toolchain, baked unless it is in the cache.
pub(crate) fn ensure(kit: &Kit) -> Result<Base> {
    let toolchain = &kit.toolchain;
    let cloudimg = toolchain.cloudimg()?;
    let config = BAKE.replace("MASKED", &MASKED.join(" "));
    let mut hash = Sha256::new();
    for part in [
        cloudimg.display().to_string(),
        toolchain.spec.k3s.pin.sha256.clone(),
        toolchain.spec.guest_helm.sha256.clone(),
        toolchain.debs().display().to_string(),
        CMDLINE.to_owned(),
        config.clone(),
    ] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let key = (hash.finalize().iter().take(8))
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .concat();
    let dir = ohm_cache::dir().join("lab").join(key);
    let base = Base {
        disk: dir.join("disk.raw"),
        kernel: cloudimg.join("vmlinuz"),
        initrd: cloudimg.join("initrd"),
    };
    if base.disk.exists() {
        return Ok(base);
    }
    ui::status("Baking", "the lab's base disk, once");
    let tmp = dir.with_extension("tmp");
    drop(fs::remove_dir_all(&tmp));
    fs::create_dir_all(&tmp)?;
    let disk = tmp.join("disk.raw");
    copy_disk(&cloudimg.join("disk.raw"), &disk)?;
    (fs::File::options().write(true).open(&disk)?).set_len(SIZE)?;
    let seed = tmp.join("seed");
    fs::create_dir_all(&seed)?;
    fs::write(seed.join("user-data"), config)?;
    fs::write(seed.join("meta-data"), "instance-id: ohm-lab\n")?;
    fs::copy(toolchain.k3s(), seed.join("k3s"))?;
    fs::copy(toolchain.guest_helm(), seed.join("helm"))?;
    // Open vSwitch, for a DPU's guest.
    let debs = seed.join("debs");
    fs::create_dir_all(&debs)?;
    for deb in fs::read_dir(toolchain.debs())? {
        let deb = deb?.path();
        fs::copy(&deb, debs.join(deb.file_name().context("a deb's name")?))?;
    }
    let iso = tmp.join("seed.iso");
    iso9660(&seed, "cidata", &iso)?;
    let console = tmp.join("console.log");
    let status = Command::new(toolchain.omega_vmm()?.join("target/release/omega-vmm"))
        .arg("--kernel")
        .arg(&base.kernel)
        .arg("--initramfs")
        .arg(&base.initrd)
        .args(["--cmdline", CMDLINE, "--cpus", "2", "--memory", "2G"])
        .args(["--root-port", "id=rp1", "--root-port", "id=rp2", "--disk"])
        .arg(format!("path={},bus=rp1", disk.display()))
        .arg("--disk")
        .arg(format!("path={},readonly=on,bus=rp2", iso.display()))
        .stdin(Stdio::null())
        .stdout(fs::File::create(&console)?)
        .status()
        .context("omega-vmm")?;
    let log = fs::read_to_string(&console).unwrap_or_default();
    ensure!(
        status.success() && log.contains("ohm: baked"),
        "baking the lab's base disk failed: its console is {}",
        console.display()
    );
    fs::remove_dir_all(&seed)?;
    fs::rename(&tmp, &dir)?;
    Ok(base)
}

/// Copies the disk `from` to `to`, its holes holes.
pub(crate) fn copy_disk(from: &Path, to: &Path) -> Result<()> {
    let mut cp = Command::new("cp");
    if cfg!(target_os = "macos") {
        // A clone, which keeps the holes.
        cp.arg("-c");
    } else {
        cp.args(["--reflink=auto", "--sparse=always"]);
    }
    run(cp.arg(from).arg(to))?;
    Ok(())
}

/// Writes an ISO 9660 image of `dir`, labelled `label`, to `out`. macOS's
/// has no Rock Ridge: Linux then has every file executable.
pub(crate) fn iso9660(dir: &Path, label: &str, out: &Path) -> Result<()> {
    // hdiutil overwrites none.
    drop(fs::remove_file(out));
    let mut iso;
    if cfg!(target_os = "macos") {
        iso = Command::new("hdiutil");
        iso.args(["makehybrid", "-quiet", "-iso", "-joliet"]).args([
            "-default-volume-name",
            label,
            "-o",
        ]);
    } else {
        iso = Command::new("genisoimage");
        iso.args(["-quiet", "-volid", label, "-joliet", "-rock", "-output"]);
    }
    run(iso.arg(out).arg(dir))?;
    Ok(())
}
