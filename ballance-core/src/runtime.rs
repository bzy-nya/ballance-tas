//! Identity of the target game environment used for replay and validation.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Declared identity of one player, engine module, or plugin binary.
/// Trace validation checks the fields; callers obtain the actual file hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentIdentity {
    pub name: String,
    pub revision: String,
    pub sha256: String,
}

/// Exact target environment. The implementation backend's own name/version
/// should be logged separately, so a Rust replay can target the same identity.
/// Stored in trace metadata to reject comparisons across different targets;
/// these values do not load plugins or apply runtime settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeIdentity {
    /// Human-readable environment label, not a configuration file path.
    pub profile: String,
    pub components: Vec<ComponentIdentity>,
    pub assets: BTreeMap<String, String>,
    pub settings: BTreeMap<String, String>,
    pub floating_point_environment: String,
}
