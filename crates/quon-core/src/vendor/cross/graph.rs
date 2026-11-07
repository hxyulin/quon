//! Adapt the shared manifest resolver's units to vendored compilation jobs.
//!
//! Workspace packages and explicit cross-target dependencies use the same
//! feature resolver, including separate host and target feature domains.

use crate::build_script::PackageInfo;
use crate::error::{Error, Result};
use crate::manifest::resolve::{Domain, UnitDep, UnitGraph, UnitKind};
use crate::manifest::workspace::Package;
use quon_model::{Handle, TargetDef, TargetSpec};
use std::path::PathBuf;

/// Package identity within one generated dependency workspace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CrateId {
    pub name: String,
    pub version: String,
}

impl std::fmt::Display for CrateId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

/// Library artifact produced by a vendored unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrateKind {
    Lib,
    ProcMacro,
}

/// One vendored compilation job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorCrateBuild {
    pub crate_id: CrateId,
    /// Cargo-normalised name (`-` → `_`) — the form used in
    /// `--extern <name>=<path>`, in artifact filenames, and as the
    /// lookup key in [`quon_model::ExternalArtifactKey`]. Stored
    /// alongside `crate_id.name` (which keeps the user-facing
    /// hyphenated form) so the scheduler doesn't need to re-derive it.
    pub cargo_target_name: String,
    pub target: TargetSpec,
    pub kind: CrateKind,
    pub manifest_dir: PathBuf,
    pub lib_path: PathBuf,
    pub edition: String,
    pub features: Vec<String>,
    pub deps: Vec<VendorDepEdge>,
    /// Set when the package has a build script that runs for this unit.
    pub build_script: Option<VendorBuildScript>,
}

/// The build script of a [`VendorCrateBuild`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorBuildScript {
    pub path: PathBuf,
    pub edition: String,
    /// Build-dep edges. Every target is [`TargetSpec::Host`].
    pub build_deps: Vec<VendorDepEdge>,
    pub package: PackageInfo,
}

/// One outgoing dep edge with its post-lowering target. The `target`
/// here is *the target the dep crate is built for*, which differs
/// from the parent's target only when the dep is a proc-macro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorDepEdge {
    pub extern_name: String,
    pub crate_id: CrateId,
    pub target: TargetSpec,
}

/// Translate resolved library units, excluding the generated workspace stub.
pub fn build_vendor_nodes(
    graph: &UnitGraph,
    target: Handle<TargetDef>,
) -> Result<Vec<VendorCrateBuild>> {
    let platform = |domain: &Domain| match domain {
        Domain::Host | Domain::HostTest => TargetSpec::Host,
        Domain::Target(_) => TargetSpec::Cross(target),
    };
    let id = |package: &Package| CrateId {
        name: package.name().to_owned(),
        version: package.id.version.to_string(),
    };
    let edges = |deps: &[UnitDep]| {
        deps.iter()
            .map(|dep| {
                let unit = &graph.units[dep.unit];
                VendorDepEdge {
                    extern_name: dep.extern_name.clone(),
                    crate_id: id(&graph.packages[unit.package]),
                    target: platform(&unit.domain),
                }
            })
            .collect()
    };
    let mut builds = Vec::new();
    for unit in &graph.units {
        if !matches!(unit.kind, UnitKind::Lib | UnitKind::ProcMacro) {
            continue;
        }
        let package = &graph.packages[unit.package];
        if package.name() == super::super::manifest_gen::WORKSPACE_PACKAGE_NAME {
            continue;
        }
        let lib = package.lib.as_ref().ok_or_else(|| {
            Error::Compile(format!(
                "vendored package {} has no library target",
                package.id
            ))
        })?;
        let build_script = unit
            .build_script
            .as_ref()
            .map(|run| -> Result<VendorBuildScript> {
                let script = &graph.units[run.script];
                let path = package.build_script.clone().ok_or_else(|| {
                    Error::Compile(format!(
                        "vendored package {} has a script unit but no build script",
                        package.id
                    ))
                })?;
                Ok(VendorBuildScript {
                    path,
                    edition: package.edition.clone(),
                    build_deps: edges(&script.deps),
                    package: PackageInfo {
                        name: package.name().to_owned(),
                        version: package.id.version.to_string(),
                        authors: package.metadata.authors.clone(),
                        description: package.metadata.description.clone(),
                        homepage: package.metadata.homepage.clone(),
                        repository: package.metadata.repository.clone(),
                        license: package.metadata.license.clone(),
                        license_file: package.metadata.license_file.clone(),
                        rust_version: package.metadata.rust_version.clone(),
                        readme: package.metadata.readme.clone(),
                        links: package.links.clone(),
                        manifest_dir: package.manifest_dir().to_path_buf(),
                        manifest_path: package.manifest_path.clone(),
                    },
                })
            })
            .transpose()?;
        builds.push(VendorCrateBuild {
            crate_id: id(package),
            cargo_target_name: lib.name.clone(),
            target: platform(&unit.domain),
            kind: if unit.kind == UnitKind::ProcMacro {
                CrateKind::ProcMacro
            } else {
                CrateKind::Lib
            },
            manifest_dir: package.manifest_dir().to_path_buf(),
            lib_path: lib.path.clone(),
            edition: lib.edition.clone(),
            features: unit.features.iter().cloned().collect(),
            deps: edges(&unit.deps),
            build_script,
        });
    }
    Ok(builds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{
        platform::TargetPlatform,
        resolve::{self, Root},
        sources::RegistrySources,
        workspace,
    };

    #[test]
    fn shared_resolver_keeps_host_features_and_build_dependencies_off_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            (
                "Cargo.toml",
                "[workspace]\n[package]\nname = 'quon-vendor-workspace'\nversion = '0.0.0'\nedition = '2021'\n[dependencies]\nconsumer = { path = 'consumer' }\n",
            ),
            ("src/lib.rs", ""),
            (
                "consumer/Cargo.toml",
                "[package]\nname = 'consumer'\nversion = '0.1.0'\nedition = '2021'\n[dependencies]\nrenamed = { package = 'helper', path = '../helper', default-features = false, features = ['lean'] }\npm = { path = '../pm' }\n[build-dependencies]\nhelper = { path = '../helper', default-features = false, features = ['script'] }\n[target.'cfg(unix)'.dependencies]\nhost-only = { path = '../host-only' }\n",
            ),
            ("consumer/src/lib.rs", ""),
            ("consumer/build.rs", "fn main() {}"),
            (
                "helper/Cargo.toml",
                "[package]\nname = 'helper'\nversion = '0.1.0'\nedition = '2021'\n[lib]\nname = 'actual_helper'\n[features]\ndefault = ['std']\nstd = []\nlean = []\nscript = []\n",
            ),
            ("helper/src/lib.rs", ""),
            (
                "pm/Cargo.toml",
                "[package]\nname = 'pm'\nversion = '0.1.0'\nedition = '2021'\n[lib]\nproc-macro = true\n[dependencies]\nhelper = { path = '../helper' }\n",
            ),
            ("pm/src/lib.rs", ""),
            (
                "host-only/Cargo.toml",
                "[package]\nname = 'host-only'\nversion = '0.1.0'\nedition = '2021'\n",
            ),
            ("host-only/src/lib.rs", ""),
        ];
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let set = workspace::load_workspace(dir.path(), &RegistrySources::default()).unwrap();
        let domain = Domain::Target("cross".into());
        let root = Root {
            package: set.member("quon-vendor-workspace").unwrap(),
            domain: domain.clone(),
            features: vec![],
            default_features: true,
        };
        let platforms = std::collections::BTreeMap::from([
            (
                domain,
                TargetPlatform::from_cfg_lines("cross", ["target_os=\"none\""]).unwrap(),
            ),
            (
                Domain::Host,
                TargetPlatform::from_cfg_lines("host", ["unix", "target_os=\"macos\""]).unwrap(),
            ),
        ]);
        let graph = resolve::resolve(&set, &[root], &[], &platforms, "host").unwrap();
        let mut targets = quon_model::Arena::default();
        let (target, _) = targets.insert(
            "cross".into(),
            TargetDef {
                name: "cross".into(),
                spec: "cross".into(),
                builtin: true,
                build_std: false,
                panic_strategy: None,
                rustc_flags: vec![],
                span: None,
            },
        );
        let builds = build_vendor_nodes(&graph, target).unwrap();
        assert_eq!(
            builds.len(),
            4,
            "only consumer, macro, and two helper units: {builds:?}"
        );
        let helper = |platform| {
            builds
                .iter()
                .find(|b| b.crate_id.name == "helper" && b.target == platform)
                .unwrap()
        };
        assert_eq!(helper(TargetSpec::Cross(target)).features, ["lean"]);
        assert_eq!(
            helper(TargetSpec::Host).features,
            ["default", "script", "std"]
        );
        assert_eq!(helper(TargetSpec::Host).cargo_target_name, "actual_helper");
        let consumer = builds
            .iter()
            .find(|b| b.crate_id.name == "consumer")
            .unwrap();
        let renamed = consumer
            .deps
            .iter()
            .find(|d| d.extern_name == "renamed")
            .unwrap();
        assert_eq!(renamed.target, TargetSpec::Cross(target));
        let script = consumer.build_script.as_ref().unwrap();
        assert_eq!(script.package.name, "consumer");
        assert_eq!(script.build_deps.len(), 1);
        assert_eq!(script.build_deps[0].target, TargetSpec::Host);
        assert!(
            builds
                .iter()
                .any(|b| b.kind == CrateKind::ProcMacro && b.target == TargetSpec::Host)
        );
    }
}
