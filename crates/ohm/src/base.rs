//! A lab's base disk: Ubuntu's cloud image with k3s, Helm and the services
//! of a lab installed, snapd gone and cloud-init's work done, so a lab
//! boots straight to Kubernetes. ohm bakes it once, by booting the cloud
//! image with cloud-init's configuration below, and keeps it in its cache,
//! named by a hash of what it is made of.
//!
//! The base has no ohm in it: a lab's `ohm-guest` comes on a disk of its
//! own, labelled `OHM`, so a new ohm needs no new base.
//!
//! A chip whose guests need more than that, as a vendor's driver, has a
//! script in `[lab] setup`. ohm boots a copy of the base to run it, once, and
//! keeps that disk in its cache too. No guest has a network, so what the
//! script installs is downloaded on the host, each file by its SHA-256.
//! `[lab.with.NAME]` is another such script, for what only some labs need: it
//! runs on a copy of that disk in turn, if `OHM_LAB_WITH` names it.

use crate::ui;
use anyhow::{Context, Result, anyhow, ensure};
use ohm_build::{Chip, Kit, LabSetup, LabTable};
use ohm_cache::run;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A base disk, and the kernel and initrd a lab boots it with.
pub(crate) struct Base {
    /// What the disk is made of, hashed.
    pub(crate) key: String,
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

/// Runs the disk of a `[lab] setup`, labelled `SETUP`, in place of what a lab
/// starts, and powers off.
const SETUP_CMDLINE: &str = "systemd.run_success_action=poweroff \
    systemd.run_failure_action=poweroff systemd.run=\"/bin/sh -c 'udevadm settle; \
    mkdir -p /run/setup; mount -o ro LABEL=SETUP /run/setup; exec sh /run/setup/run'\"";

/// What it runs. The last line is how ohm knows that all went well.
const SETUP_RUN: &str = r#"set -e
export DEBIAN_FRONTEND=noninteractive HOME=/root
cd /run/setup/files
/run/setup/setup
sync
echo "ohm: set up"
"#;

/// The longest name of a file on an ISO 9660 image with Joliet.
const JOLIET: usize = 64;

/// Names what of `[lab.with]` a lab has, with commas. The lab's supervisor
/// has it from `ohm up`.
const WITH: &str = "OHM_LAB_WITH";

/// The disk of `chip`'s guests: the base, set up as `[lab]` and `WITH` say.
pub(crate) fn ensure(kit: &Kit, chip: &Chip) -> Result<Base> {
    let with = std::env::var(WITH).unwrap_or_default();
    let setups = (chip.resources.lab.setups(&with)).map_err(|e| anyhow!(e))?;
    (setups.iter()).try_fold(bare(kit)?, |base, setup| set_up(kit, chip, base, setup))
}

/// `base` with `setup`'s script run on it, unless that is in the cache.
fn set_up(kit: &Kit, chip: &Chip, base: Base, setup: &LabSetup) -> Result<Base> {
    let read = |path: &Path| {
        fs::read_to_string(chip.dir.join(path)).with_context(|| path.display().to_string())
    };
    let script = read(&setup.setup)?;
    let list = (setup.files.as_deref().map(read).transpose()?).unwrap_or_default();
    let key = hash(&[&base.key, SETUP_CMDLINE, SETUP_RUN, &script, &list]);
    let dir = ohm_cache::dir().join("lab").join(&key);
    let made = Base {
        key,
        disk: dir.join("disk.raw"),
        ..base
    };
    if made.disk.exists() {
        return Ok(made);
    }
    let tmp = scratch(&dir)?;
    let seed = tmp.join("seed");
    let files = seed.join("files");
    fs::create_dir_all(&files)?;
    for (sha256, url, name) in LabTable::downloads(&list).map_err(|e| anyhow!("files: {e}"))? {
        ensure!(
            !name.is_empty() && name.len() <= JOLIET,
            "{url}: its name is not 1 to {JOLIET} characters"
        );
        let to = files.join(name);
        ensure!(!to.exists(), "files has two of {name}");
        let file = (kit.toolchain).file(url, sha256, &mut |verb, what| ui::status(verb, what))?;
        fs::copy(file, to)?;
    }
    fs::write(seed.join("run"), SETUP_RUN)?;
    fs::write(seed.join("setup"), script)?;
    fs::set_permissions(seed.join("setup"), fs::Permissions::from_mode(0o755))?;
    ui::status("Setting up", "the lab's disk, once");
    let disk = tmp.join("disk.raw");
    copy_disk(&base.disk, &disk)?;
    let iso = tmp.join("seed.iso");
    iso9660(&seed, "SETUP", &iso)?;
    let cmdline = format!("{CMDLINE} {SETUP_CMDLINE}");
    boot(kit, &made, &disk, &iso, &cmdline, "ohm: set up")
        .with_context(|| format!("{} failed", setup.setup.display()))?;
    fs::remove_dir_all(&seed)?;
    fs::remove_file(&iso)?;
    fs::rename(&tmp, &dir)?;
    Ok(made)
}

/// Each of `parts`, hashed: a name in the cache.
fn hash(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let digest = hash.finalize();
    digest
        .iter()
        .take(8)
        .fold(String::new(), |hex, b| hex + &format!("{b:02x}"))
}

/// A new directory to fill, and then to rename to `dir`.
fn scratch(dir: &Path) -> Result<PathBuf> {
    let tmp = dir.with_extension("tmp");
    drop(fs::remove_dir_all(&tmp));
    fs::create_dir_all(&tmp)?;
    Ok(tmp)
}

/// Boots `disk` with `base`'s kernel, and `iso` beside it, until it powers
/// off, having said `done` on its console.
fn boot(kit: &Kit, base: &Base, disk: &Path, iso: &Path, cmdline: &str, done: &str) -> Result<()> {
    let console = disk.with_file_name("console.log");
    let status = Command::new(kit.toolchain.omega_vmm()?.join("target/release/omega-vmm"))
        .arg("--kernel")
        .arg(&base.kernel)
        .arg("--initramfs")
        .arg(&base.initrd)
        .args(["--cmdline", cmdline, "--cpus", "4", "--memory", "4G"])
        .args(["--root-port", "id=rp1", "--root-port", "id=rp2", "--disk"])
        .arg(format!("path={},bus=rp1", disk.display()))
        .arg("--disk")
        .arg(format!("path={},readonly=on,bus=rp2", iso.display()))
        .stdin(Stdio::null())
        .stdout(fs::File::create(&console)?)
        .status()
        .context("omega-vmm")?;
    let log = String::from_utf8_lossy(&fs::read(&console)?).into_owned();
    let said = log.lines().any(|l| l.trim_end().ends_with(done));
    ensure!(
        status.success() && said,
        "its console is {}",
        console.display()
    );
    Ok(())
}

/// The base of `kit`'s toolchain, baked unless it is in the cache.
fn bare(kit: &Kit) -> Result<Base> {
    let toolchain = &kit.toolchain;
    let cloudimg = toolchain.cloudimg()?;
    let config = BAKE.replace("MASKED", &MASKED.join(" "));
    let key = hash(&[
        &cloudimg.display().to_string(),
        &toolchain.spec.k3s.pin.sha256,
        &toolchain.spec.guest_helm.sha256,
        &toolchain.debs().display().to_string(),
        CMDLINE,
        &config,
    ]);
    let dir = ohm_cache::dir().join("lab").join(&key);
    let base = Base {
        key,
        disk: dir.join("disk.raw"),
        kernel: cloudimg.join("vmlinuz"),
        initrd: cloudimg.join("initrd"),
    };
    if base.disk.exists() {
        return Ok(base);
    }
    ui::status("Baking", "the lab's base disk, once");
    let tmp = scratch(&dir)?;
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
    boot(kit, &base, &disk, &iso, CMDLINE, "ohm: baked")
        .context("baking the lab's base disk failed")?;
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
