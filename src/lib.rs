//! SigmaOS-container-runtime — OCI container runtime core.
//!
//! Image unpack planning, container configuration generation,
//! namespace/cgroup setup specs, and the container lifecycle state
//! machine. The crate produces validated specs; low-level execution
//! lives in the runtime driver.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Errors from the runtime core.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    #[error("invalid container id '{0}'")]
    BadId(String),
    #[error("container '{0}' already exists")]
    Exists(String),
    #[error("container '{0}' not found")]
    NotFound(String),
    #[error("invalid state transition {0} -> {1}")]
    BadTransition(ContainerState, ContainerState),
    #[error("invalid image reference '{0}'")]
    BadImage(String),
    #[error("duplicate mount destination '{0}'")]
    DuplicateMount(PathBuf),
    #[error("executable not found in image config")]
    NoEntrypoint,
}

/// Container lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerState {
    /// Created but never started.
    Created,
    /// Running.
    Running,
    /// Paused (frozen cgroup).
    Paused,
    /// Stopped; exit code retained.
    Stopped,
    /// Removed from runtime state.
    Removed,
}

impl std::fmt::Display for ContainerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Removed => "removed",
        };
        f.write_str(s)
    }
}

impl ContainerState {
    fn can_transition_to(self, next: Self) -> bool {
        use ContainerState::*;
        matches!(
            (self, next),
            (Created, Running)
                | (Created, Removed)
                | (Running, Paused)
                | (Running, Stopped)
                | (Paused, Running)
                | (Paused, Stopped)
                | (Stopped, Running)   // restart
                | (Stopped, Removed)
                | (Removed, Created) // id reuse after GC
        )
    }
}

/// Validated container identifier: `[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}`.
pub fn valid_container_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Namespace set to unshare for isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Namespaces {
    pub pid: bool,
    pub network: bool,
    pub mount: bool,
    pub ipc: bool,
    pub uts: bool,
    #[serde(default)]
    pub user: bool,
    #[serde(default)]
    pub cgroup: bool,
}

/// Resource limits (cgroup spec).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Resources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids_max: Option<u64>,
}

/// One bind/volume mount.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mount {
    pub source: PathBuf,
    pub destination: PathBuf,
    #[serde(default)]
    pub read_only: bool,
    /// "bind" | "tmpfs" | "proc" | "sysfs" | "devpts" | "cgroup"
    #[serde(default = "default_fs_type")]
    pub fs_type: String,
}

fn default_fs_type() -> String {
    "bind".to_string()
}

/// Environment variable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvVar {
    pub key: String,
    pub value: String,
}

/// Full container configuration (OCI-runtime-spec aligned subset).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerConfig {
    pub id: String,
    /// Image reference, e.g. "registry.example.com/app:1.2".
    pub image: String,
    /// Entrypoint argv (overrides image config when set).
    #[serde(default)]
    pub entrypoint: Vec<String>,
    /// Args appended to entrypoint.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<EnvVar>,
    #[serde(default)]
    pub mounts: Vec<Mount>,
    #[serde(default)]
    pub namespaces: Namespaces,
    #[serde(default)]
    pub resources: Resources,
    /// Working directory inside container.
    #[serde(default)]
    pub cwd: PathBuf,
}

impl ContainerConfig {
    /// Validate the config; returns Err on the first problem.
    pub fn validate(&self) -> Result<(), RuntimeError> {
        if !valid_container_id(&self.id) {
            return Err(RuntimeError::BadId(self.id.clone()));
        }
        if self.image.trim().is_empty() || self.image.contains(char::is_whitespace) {
            return Err(RuntimeError::BadImage(self.image.clone()));
        }
        let mut dests = std::collections::BTreeSet::new();
        for m in &self.mounts {
            if !dests.insert(m.destination.clone()) {
                return Err(RuntimeError::DuplicateMount(m.destination.clone()));
            }
            if !m.destination.is_absolute() {
                return Err(RuntimeError::BadId(format!(
                    "mount destination '{}' is not absolute",
                    m.destination.display()
                )));
            }
        }
        for e in &self.env {
            if e.key.is_empty() || e.key.contains('=') || e.key.contains('\0') {
                return Err(RuntimeError::BadId(format!("bad env key '{}'", e.key)));
            }
        }
        Ok(())
    }

    /// Effective argv: entrypoint + args, or image-provided default.
    pub fn argv(&self) -> Result<Vec<String>, RuntimeError> {
        if self.entrypoint.is_empty() {
            return Err(RuntimeError::NoEntrypoint);
        }
        let mut v = self.entrypoint.clone();
        v.extend(self.args.iter().cloned());
        Ok(v)
    }
}

/// Image manifest subset used for unpack planning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageManifest {
    /// Registry/repo:tag reference.
    pub reference: String,
    /// Digest for content verification.
    pub digest: String,
    /// Layers in order (lower first).
    pub layers: Vec<String>,
    /// Config blob describing entrypoint/env.
    #[serde(default)]
    pub config: Option<ImageConfig>,
}

/// Image config blob subset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageConfig {
    #[serde(default)]
    pub entrypoint: Vec<String>,
    #[serde(default)]
    pub cmd: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
}

impl ImageConfig {
    /// Merge entrypoint+cmd into effective argv (OCI semantics:
    /// entrypoint wins; cmd appends unless entrypoint empty).
    pub fn effective_argv(&self) -> Vec<String> {
        if self.entrypoint.is_empty() {
            self.cmd.clone()
        } else {
            let mut v = self.entrypoint.clone();
            v.extend(self.cmd.iter().cloned());
            v
        }
    }
}

/// Plan for unpacking an image: ordered layer operations.
#[derive(Debug, Clone, PartialEq)]
pub struct UnpackPlan {
    pub reference: String,
    pub digest: String,
    /// Layers bottom-to-top as (digest, whiteouts_expected).
    pub layers: Vec<LayerOp>,
}

/// One layer operation.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerOp {
    pub digest: String,
    /// Whether the layer may contain whiteout files.
    pub may_contain_whiteouts: bool,
}

impl UnpackPlan {
    /// Build an unpack plan from a manifest. Validates digest format
    /// and non-empty layer list.
    pub fn from_manifest(m: &ImageManifest) -> Result<Self, RuntimeError> {
        if m.layers.is_empty() {
            return Err(RuntimeError::BadImage(m.reference.clone()));
        }
        if !m.digest.starts_with("sha256:") || m.digest.len() != 71 {
            return Err(RuntimeError::BadImage(format!("bad digest '{}'", m.digest)));
        }
        Ok(UnpackPlan {
            reference: m.reference.clone(),
            digest: m.digest.clone(),
            layers: m
                .layers
                .iter()
                .map(|d| LayerOp {
                    digest: d.clone(),
                    may_contain_whiteouts: true,
                })
                .collect(),
        })
    }
}

/// A container instance tracked by the runtime.
#[derive(Debug, Clone)]
pub struct Container {
    pub config: ContainerConfig,
    pub state: ContainerState,
    pub exit_code: Option<i32>,
}

/// Runtime registry: containers by id.
#[derive(Debug, Default)]
pub struct Runtime {
    containers: BTreeMap<String, Container>,
}

impl Runtime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a container in `Created` state.
    pub fn create(&mut self, config: ContainerConfig) -> Result<(), RuntimeError> {
        config.validate()?;
        if self.containers.contains_key(&config.id) {
            return Err(RuntimeError::Exists(config.id));
        }
        self.containers.insert(
            config.id.clone(),
            Container {
                config,
                state: ContainerState::Created,
                exit_code: None,
            },
        );
        Ok(())
    }

    /// Transition a container's state, enforcing the lifecycle graph.
    pub fn transition(&mut self, id: &str, next: ContainerState) -> Result<(), RuntimeError> {
        let c = self
            .containers
            .get_mut(id)
            .ok_or_else(|| RuntimeError::NotFound(id.to_string()))?;
        if !c.state.can_transition_to(next) {
            return Err(RuntimeError::BadTransition(c.state, next));
        }
        c.state = next;
        if next == ContainerState::Stopped && c.exit_code.is_none() {
            c.exit_code = Some(0);
        }
        Ok(())
    }

    /// Record a non-zero exit when stopping.
    pub fn stop_with_code(&mut self, id: &str, code: i32) -> Result<(), RuntimeError> {
        self.transition(id, ContainerState::Stopped)?;
        if let Some(c) = self.containers.get_mut(id) {
            c.exit_code = Some(code);
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Container> {
        self.containers.get(id)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), RuntimeError> {
        let c = self
            .containers
            .get(id)
            .ok_or_else(|| RuntimeError::NotFound(id.to_string()))?;
        if c.state == ContainerState::Running || c.state == ContainerState::Paused {
            return Err(RuntimeError::BadTransition(
                c.state,
                ContainerState::Removed,
            ));
        }
        self.containers.remove(id);
        Ok(())
    }

    pub fn list(&self) -> Vec<&Container> {
        self.containers.values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(id: &str) -> ContainerConfig {
        ContainerConfig {
            id: id.to_string(),
            image: "registry.example.com/app:1.0".to_string(),
            entrypoint: vec!["/app".to_string()],
            args: vec!["--serve".to_string()],
            env: vec![],
            mounts: vec![],
            namespaces: Namespaces {
                pid: true,
                network: true,
                mount: true,
                ipc: true,
                uts: true,
                user: false,
                cgroup: false,
            },
            resources: Resources::default(),
            cwd: PathBuf::from("/"),
        }
    }

    #[test]
    fn container_id_validation() {
        // Arrange & Act & Assert
        assert!(valid_container_id("abc123"));
        assert!(valid_container_id("a.b-c_d"));
        assert!(!valid_container_id(""));
        assert!(!valid_container_id("-lead"));
        assert!(!valid_container_id("has space"));
        assert!(!valid_container_id(&"x".repeat(129)));
    }

    #[test]
    fn create_and_lifecycle_transitions() {
        // Arrange
        let mut r = Runtime::new();
        r.create(config("c1")).unwrap();
        // Act & Assert
        assert_eq!(r.get("c1").unwrap().state, ContainerState::Created);
        r.transition("c1", ContainerState::Running).unwrap();
        r.transition("c1", ContainerState::Paused).unwrap();
        r.transition("c1", ContainerState::Running).unwrap();
        r.transition("c1", ContainerState::Stopped).unwrap();
        assert_eq!(r.get("c1").unwrap().exit_code, Some(0));
        r.transition("c1", ContainerState::Running).unwrap(); // restart allowed
    }

    #[test]
    fn invalid_transitions_rejected() {
        // Arrange
        let mut r = Runtime::new();
        r.create(config("c2")).unwrap();
        // Act & Assert
        assert!(matches!(
            r.transition("c2", ContainerState::Stopped),
            Err(RuntimeError::BadTransition(
                ContainerState::Created,
                ContainerState::Stopped
            ))
        ));
        assert!(matches!(
            r.transition("missing", ContainerState::Running),
            Err(RuntimeError::NotFound(_))
        ));
    }

    #[test]
    fn remove_requires_stopped_or_created() {
        // Arrange
        let mut r = Runtime::new();
        r.create(config("c3")).unwrap();
        r.transition("c3", ContainerState::Running).unwrap();
        // Act & Assert
        assert!(r.remove("c3").is_err());
        r.transition("c3", ContainerState::Stopped).unwrap();
        assert!(r.remove("c3").is_ok());
    }

    #[test]
    fn duplicate_mount_destination_rejected() {
        // Arrange
        let mut c = config("c4");
        c.mounts.push(Mount {
            source: PathBuf::from("/a"),
            destination: PathBuf::from("/data"),
            read_only: false,
            fs_type: "bind".into(),
        });
        c.mounts.push(Mount {
            source: PathBuf::from("/b"),
            destination: PathBuf::from("/data"),
            read_only: true,
            fs_type: "bind".into(),
        });
        let mut r = Runtime::new();
        // Act & Assert
        assert!(matches!(r.create(c), Err(RuntimeError::DuplicateMount(_))));
    }

    #[test]
    fn argv_prefers_entrypoint() {
        // Arrange
        let c = config("c5");
        // Act
        let argv = c.argv().unwrap();
        // Assert
        assert_eq!(argv, vec!["/app".to_string(), "--serve".to_string()]);
        let mut no_ep = c.clone();
        no_ep.entrypoint = vec![];
        assert!(matches!(no_ep.argv(), Err(RuntimeError::NoEntrypoint)));
    }

    #[test]
    fn image_config_effective_argv() {
        // Arrange
        let ic = ImageConfig {
            entrypoint: vec!["/init".into()],
            cmd: vec!["serve".into()],
            env: vec![],
            working_dir: None,
        };
        // Act & Assert
        assert_eq!(
            ic.effective_argv(),
            vec!["/init".to_string(), "serve".to_string()]
        );
        let no_ep = ImageConfig {
            entrypoint: vec![],
            cmd: vec!["app".into()],
            env: vec![],
            working_dir: None,
        };
        assert_eq!(no_ep.effective_argv(), vec!["app".to_string()]);
    }

    #[test]
    fn unpack_plan_validates_manifest() {
        // Arrange
        let good = ImageManifest {
            reference: "app:1".into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            layers: vec!["sha256:b".to_string(); 2],
            config: None,
        };
        // Act & Assert
        let plan = UnpackPlan::from_manifest(&good).unwrap();
        assert_eq!(plan.layers.len(), 2);
        let bad = ImageManifest {
            digest: "md5:xyz".into(),
            ..good.clone()
        };
        assert!(UnpackPlan::from_manifest(&bad).is_err());
        let empty = ImageManifest {
            layers: vec![],
            ..good
        };
        assert!(UnpackPlan::from_manifest(&empty).is_err());
    }

    #[test]
    fn stop_with_code_records_exit() {
        // Arrange
        let mut r = Runtime::new();
        r.create(config("c6")).unwrap();
        r.transition("c6", ContainerState::Running).unwrap();
        // Act
        r.stop_with_code("c6", 137).unwrap();
        // Assert
        let c = r.get("c6").unwrap();
        assert_eq!(c.state, ContainerState::Stopped);
        assert_eq!(c.exit_code, Some(137));
    }
}
