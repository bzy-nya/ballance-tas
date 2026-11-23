use super::{Error, Resource, ResourcePack, Result};
use ballance_runtime::{
    level::FramePlan,
    rules::{Definition, Machine},
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn belongs_to_level(entry: &Resource, level: &str) -> bool {
    !entry.namespace.to_ascii_lowercase().starts_with("level_")
        || entry.namespace.eq_ignore_ascii_case(level)
}

pub(super) fn rules_filename(number: u8) -> String {
    format!("Level_{number:02}.rules.json")
}

impl ResourcePack {
    pub(crate) fn load_level_rules(&self, number: u8) -> Result<(Machine, String)> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| Error("level rules require an asset root".into()))?;
        let path = root.join("runtime").join(rules_filename(number));
        let bytes = read(&path)?;
        let definition: Definition = serde_json::from_slice(&bytes)
            .map_err(|e| Error(format!("{}: {e}", path.display())))?;
        let machine = if definition.level == number {
            Machine::new(definition)
        } else {
            None
        }
        .ok_or_else(|| Error(format!("invalid level rules {}", path.display())))?;
        Ok((machine, format!("{:x}", Sha256::digest(bytes))))
    }

    pub(crate) fn prepare_rule_frame(&mut self, plan: &FramePlan) -> Result<FramePlan> {
        let mut plan = plan.clone();
        plan.entry = self.resolve(&plan.entry)?.namespace.clone();
        plan.scene = self.resolve(&plan.scene)?.namespace.clone();
        self.resources
            .retain(|_, entry| belongs_to_level(entry, &plan.scene));
        Ok(plan)
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| Error(format!("{}: {e}", path.display())))
}
