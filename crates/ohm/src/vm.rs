//! What a guest with the chip in it needs: omega-vmm and its guest image,
//! and over that image the chip's overlay: `ohm-guest`, the chip's driver,
//! if it has one, and the files of its `guest/`; and on Ubuntu, for a chip
//! with a `Dockerfile`, Kubernetes and the chip's image.

use crate::driver::Driver;
use crate::image::Kubernetes;
use crate::project::{self, Project};
use crate::ui;
use anyhow::{Result, ensure};
use ohm_build::{Kit, Os};
use ohm_toolchain::Component;
use std::path::PathBuf;

const MUSL: &str = "x86_64-unknown-linux-musl";

pub(crate) struct Guest {
    /// The omega-vmm checkout, built.
    pub(crate) omega_vmm: PathBuf,
    /// The chip's overlay of the guest image.
    pub(crate) overlay: PathBuf,
    pub(crate) driver: Option<Driver>,
    /// The files of the chip's `guest/`.
    pub(crate) files: Vec<PathBuf>,
    /// Kubernetes, for link 0's guest on Ubuntu.
    pub(crate) kubernetes: Option<Kubernetes>,
}

impl Guest {
    /// Installs and builds what a guest of `project` needs; and Ubuntu's
    /// cloud image, if `ubuntu`.
    pub(crate) fn prepare(kit: &Kit, project: &Project, ubuntu: bool) -> Result<Self> {
        let mut components = vec![Component::Cad, Component::Rdl, Component::Vm];
        if ubuntu {
            components.push(Component::Ubuntu);
        }
        project::install(kit, &components)?;
        let omega_vmm = kit.toolchain.omega_vmm()?;
        ui::status("Building", "ohm-guest");
        project::build_kit(kit, &["ohm-guest"], Some(MUSL))?;
        let driver = Driver::of(project, &omega_vmm)?;
        let mut modules = Vec::new();
        if let Some(driver) = &driver {
            ui::status("Building", &format!("driver {}", driver.name));
            modules.push(driver.build(kit)?);
        }
        let files = project.chip.guest_files()?;
        let kubernetes = match project.chip.dockerfile() {
            Some(dockerfile) => {
                ensure!(
                    project.chip.manifest.os == Os::Ubuntu,
                    "{} is for pods, which need os = \"ubuntu\" in [chip]",
                    dockerfile.display()
                );
                Some(Kubernetes::prepare(
                    kit,
                    &project.chip,
                    &dockerfile,
                    &project.out,
                )?)
            }
            None => None,
        };
        let overlay = project.out.join("guest.cpio");
        let ohm_guest = (project.target).join(MUSL).join("release/ohm-guest");
        ohm_toolchain::overlay(&overlay, &ohm_guest, &modules, &files)?;
        Ok(Self {
            omega_vmm,
            overlay,
            driver,
            files,
            kubernetes,
        })
    }

    /// The guest's modules, for the e2e runner.
    pub(crate) fn modules(&self) -> Vec<PathBuf> {
        self.driver.iter().map(Driver::module).collect()
    }
}
