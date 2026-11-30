//! Object, parameter and event bindings available to the host for either scene representation.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Operands {
    pub target: Option<u32>,
    pub input_parameters: Vec<u32>,
    pub output_parameters: Vec<u32>,
    pub local_parameters: Vec<u32>,
    pub input_ports: Vec<u32>,
    pub output_ports: Vec<u32>,
}
/// Named game hooks bound by the level compiler.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GameBindings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_message: Option<u32>,
    /// The gameplay scene fades the ball during replacement and respawn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ball_fade: bool,
    pub extra_life_emitters: Vec<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_text: Option<MenuText>,
}

/// Each menu label reads one row of the translation table in the selected language.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuText {
    pub language: u32,
    pub labels: Vec<(i32, u32)>,
}

/// Scene references exposed to the host for object lookup, copy and parameter binding.
#[derive(Debug, Default, Clone)]
pub struct SceneAction {
    pub operands: Operands,
    pub effect: Option<Effect>,
    pub owner: Option<u32>,
    pub parameter_owner: Option<u32>,
    pub ancestors: Vec<u32>,
    pub owned: Vec<u32>,
    pub particle_only: bool,
}

/// Immutable actions are contiguous. The scene address table costs one
/// word per address even when most scene objects have no gameplay code.
#[derive(Debug, Default)]
pub struct ActionTable {
    positions: Box<[u32]>,
    code: Box<[(u32, SceneAction)]>,
}
impl ActionTable {
    pub fn new(
        slots: usize,
        entries: impl IntoIterator<Item = (u32, SceneAction)>,
    ) -> crate::Result<Self> {
        let code: Box<[_]> = entries.into_iter().collect();
        let mut positions = vec![u32::MAX; slots].into_boxed_slice();
        for (index, (slot, _)) in code.iter().enumerate() {
            let pos = positions
                .get_mut(*slot as usize)
                .ok_or_else(|| crate::Error("action lies outside the scene".into()))?;
            if *pos != u32::MAX {
                return Err(crate::Error("duplicate scene action".into()));
            }
            *pos = index as u32;
        }
        Ok(Self { positions, code })
    }
    pub fn get_indexed(&self, id: u32) -> Option<(usize, &SceneAction)> {
        let pos = *self.positions.get(id as usize)? as usize;
        Some((pos, &self.code.get(pos)?.1))
    }
    pub fn get(&self, &id: &u32) -> Option<&SceneAction> {
        Some(self.get_indexed(id)?.1)
    }
    pub fn contains_key(&self, id: &u32) -> bool {
        self.get(id).is_some()
    }
    pub fn iter(&self) -> impl Iterator<Item = (u32, &SceneAction)> {
        self.code.iter().map(|(id, i)| (*id, i))
    }
}
impl std::ops::Index<&u32> for ActionTable {
    type Output = SceneAction;
    fn index(&self, id: &u32) -> &SceneAction {
        self.get(id).expect("bound instruction address")
    }
}
#[derive(Debug, Default)]
pub struct SceneBindings {
    pub actions: ActionTable,
    pub template_members: BTreeMap<u32, Vec<u32>>,
    pub trail_actors: BTreeSet<u32>,
    pub game: GameBindings,
    pub expressions: Box<[(u32, crate::scene::operation::Expression)]>,

    pub flow_links: BTreeSet<u32>,

    pub reserved: BTreeSet<u32>,
}

impl SceneBindings {
    pub fn new(
        slots: usize,
        actions: BTreeMap<u32, SceneAction>,
        expressions: Box<[(u32, crate::scene::operation::Expression)]>,
        reserved: BTreeSet<u32>,
        flow_links: BTreeSet<u32>,
        game: GameBindings,
    ) -> crate::Result<Self> {
        Ok(Self {
            actions: ActionTable::new(slots, actions)?,
            expressions,
            reserved,
            flow_links,
            game,
            ..Default::default()
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FlowPoint {
    Output { node: u32, slot: usize },
    Link(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    ActivateScript,
    AddRow,
    AddToGroup,
    BezierProgression,
    BinaryMemory,
    BinarySwitch,
    BoxBoxIntersection,
    BroadcastMessage,
    Calculator,
    ChangeScreenMode,
    ChangeTextureVideoFormat,
    ChangeValueIf,
    ClearArray,
    CollectionIterator,
    ConvertPixelHomogen,
    Counter,
    CounterV1,
    CounterV2,
    CreateFontEx,
    CreateString,
    CreateSystemFont,
    DeactivateObject,
    DeactivateScript,
    Debug,
    DebugOn,
    Delayer,
    DeleteCollisionSurfaces,
    DeleteDynamicObjects,
    ExecuteScript,
    ExitToSystem,
    Extra,
    FillGroupByClass,
    FlushTextures,
    GetCell,
    GetCurrentDirectory,
    GetEnvironmentVariable,
    GetHighest,
    GetKeyRow,
    GetMemoryStatus,
    GetNearestInGroup,
    GetProfilerValues,
    GetRow,
    GetSoundProperties,
    GetSubString,
    GroupIterator,
    HasAttribute,
    Hide,
    Identity,
    InputString,
    InputString693E,
    InsertColumn,
    Interpolator,
    Iterator,
    IteratorIf,
    KeyEvent,
    KeyWaiter,
    KeyWaiter2FFB,
    LinearProgression,
    LinearVolume,
    ListDriver,
    ListScreenModes,
    LoadDatabase,
    LoadString,
    LookAt,
    LookAt3D48,
    MiniCalculator,
    MouseWaiter,
    MovieLoad,
    MoviePlayer,
    Nop,
    ObjectCopyV1,
    ObjectCopyV2,
    ObjectCreate,
    ObjectDelete,
    ObjectLoad,
    ObjectsWithAttributeIterator,
    Op,
    OperationSystem,
    PanningControl,
    ParameterSelector,
    PerSecond,
    Physicalize,
    PhysicsCollDetection,
    PhysicsContinuousContact,
    PhysicsImpulse,
    PhysicsWakeUp,
    PitchControl,
    PlanarFilter,
    PlanarParticleSystem,
    PlayAnimation3Entity,
    PlayGlobalAnimation,
    PlaySoundInstance,
    PlayerActive,
    PointParticleSystem,
    PositionOnCurve,
    PreloadTextures,
    ProximityVolumeControl,
    PushButton2,
    Random,
    RandomSwitch,
    RayIntersection,
    ReadRegistry,
    ReflectionMapping,
    RegisterArray,
    RemoveAttribute,
    RemoveColumn,
    RemoveKeyRow,
    RemoveRow,
    RemoveRowIf,
    ReplacePath,
    RestoreIc,
    RestoreIc7E0F,
    Rotate,
    RowSearch,
    SaveDatabase,
    SaveIc,
    Scale,
    ScaleableProximity,
    ScanString,
    SendMessage,
    SendMessageToGroup,
    Sequencer,
    Set2Material,
    Set2dSprite,
    SetAlphaTest,
    SetAsActiveCamera,
    SetAttribute,
    SetBackgroundColor,
    SetBlendModes,
    SetCell,
    SetClippingPlanes,
    SetComponent,
    SetCurrentSlot,
    SetDatabaseProperties,
    SetDiffuse,
    SetDynamicPosition,
    SetEmissive,
    SetEulerOrientation,
    SetFog,
    SetFontProperties,
    SetLightColor,
    SetMaterialBuffer,
    SetMipMapLevel,
    SetMipMapping,
    SetParent,
    SetPhysicsBallJoint,
    SetPhysicsForce,
    SetPhysicsGlobals,
    SetPhysicsHinge,
    SetPhysicsSlider,
    SetPhysicsSpring,
    SetPosition,
    SetPrelitColor,
    SetRow,
    SetTexture,
    SetWorldMatrix,
    Show,
    ShowMouseCursor,
    SimpleShadow,
    Sky,
    SortRows,
    SoundLoad,
    SpeedOMeter,
    SphericalParticleSystem,
    SplitString,
    Statistics,
    StreamingEvent,
    SwitchOnMessage,
    SwitchOnParameter,
    Test,
    TestCell,
    TextDisplay,
    TextureInfo,
    TextureLoad,
    TextureScroller,
    TextureSine,
    Threshold,
    TimeSettings,
    TimedependentPointParticlesystem,
    Timer,
    TimerA2A5,
    Ui2Picking,
    Ui2TextV1,
    Ui2TextV2,
    ValueCount,
    VolumeControl,
    WaitForAll,
    WaitMessage,
    WavePlayer,
}
