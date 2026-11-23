//! Offline-lowered construction batches for a shipped level.
use crate::effect::Effect;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assembly {
    pub entry: u32,
    /// One batch per scheduled frame. Empty batches preserve authored waits.
    pub frames: Vec<Vec<Command>>,
    pub sound_preload: Option<SoundPreload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout: Vec<LayoutRecord>,
}

/// A reference into a shipped resource or one of its deterministically named
/// template instances. Live CK object identifiers are allocated at startup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneRef {
    pub resource: String,
    pub slot: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedValue {
    Bytes([u32; 2], Vec<u8>),
    Object([u32; 2], Option<SceneRef>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operands {
    pub target: Option<SavedValue>,
    pub inputs: Vec<Option<SavedValue>>,
    pub locals: Vec<Option<SavedValue>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutOperation {
    Fields(Vec<(u32, SavedValue)>),
    Placement {
        entity: SceneRef,
        matrix: [[u32; 4]; 4],
        hierarchy: bool,
    },
    Template(Operands),
    Body(Operands),
    Table(Operands),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutRecord {
    pub call: Call,
    pub operation: LayoutOperation,
}

/// A bound scene operation and its input and result variants. The binding
/// still resolves live object references through the loaded scene instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call(pub u32, pub Effect, pub u32, pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberSelection {
    pub binding: u32,
    pub source: u32,
    pub group: bool,
    pub member: u32,
    pub ordinal: u32,
}

/// Preload the live sound group. One sound is started per frame and stopped
/// on the following frame, before beginning the next sound.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoundPreload {
    pub sounds: MemberSelection,
    pub start: Vec<Call>,
    pub stop: Vec<Call>,
    pub finish: Vec<Call>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Call(Call),
    Layout(u32),
    WaitForScript {
        binding: u32,
        script: u32,
    },
    InsertMember {
        binding: u32,
        group: u32,
        member: u32,
    },
    Place {
        binding: u32,
        entity: u32,
        transform: u32,
        hierarchy: Option<u32>,
    },
    SelectMember {
        selection: MemberSelection,
        index: i32,
        present: Option<bool>,
    },
}
