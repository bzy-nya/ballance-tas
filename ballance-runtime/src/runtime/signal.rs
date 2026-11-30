//! Strongly-typed, allocation-free internal gameplay and menu signals.
use ballance_host::scene::{Message, Recipient};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Signal {
    Loaded,
    Deleted,
    DeletedLoadId,
    DeletedAll,
    PartLoaded,
    StartMenu,
    LoadLevel,
    StartLevel,
    ResetLevel,
    PauseLevel,
    UnpauseLevel,
    ExitLevel,
    NextLevel,
    Dead,
    EndLevel,
    ExitGame,
    MouseOn,
    MouseOff,
    BlendFadeIn,
    BlendFadeOut,
    TutorialReady,
    BallNavActivate,
    BallNavDeactivate,
    CamNavActivate,
    CamNavDeactivate,
    LevelFinish,
    GameOver,
    CheckpointReached,
    LastCheckpointReached,
    LifeUp,
    SubLife,
    BallOff,
    Extrapoint,
    ExtrapointHit,
    ExtrapointPieces,
    CounterActive,
    CounterInactive,
    StartMusic,
    EndMusic,
    MenuClick,
    MenuLoad,
    MenuDong,
    MenuHighscore,
    Trafo,
    BallLightning,
    Thunder,
    Refresh,
    EnterZone,
    ExitZone,
}

impl Signal {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(match bytes {
            b"Loaded" => Self::Loaded,
            b"deleted" => Self::Deleted,
            b"Deleted_LoadID" => Self::DeletedLoadId,
            b"Deleted_All" => Self::DeletedAll,
            b"Part_Loaded" => Self::PartLoaded,
            b"Start Menu" => Self::StartMenu,
            b"Load Level" => Self::LoadLevel,
            b"Start Level" => Self::StartLevel,
            b"Reset Level" => Self::ResetLevel,
            b"Pause Level" => Self::PauseLevel,
            b"Unpause Level" => Self::UnpauseLevel,
            b"Exit Level" => Self::ExitLevel,
            b"Next Level" => Self::NextLevel,
            b"Dead" => Self::Dead,
            b"End Level" => Self::EndLevel,
            b"Exit Game" => Self::ExitGame,
            b"Mouse On" => Self::MouseOn,
            b"Mouse Off" => Self::MouseOff,
            b"Blend FadeIn" => Self::BlendFadeIn,
            b"Blend FadeOut" => Self::BlendFadeOut,
            b"Tutorial Ready" => Self::TutorialReady,
            b"BallNav activate" => Self::BallNavActivate,
            b"BallNav deactivate" => Self::BallNavDeactivate,
            b"CamNav activate" => Self::CamNavActivate,
            b"CamNav deactivate" => Self::CamNavDeactivate,
            b"Level_Finish" => Self::LevelFinish,
            b"Game Over" => Self::GameOver,
            b"Checkpoint reached" => Self::CheckpointReached,
            b"last Checkpoint reached" => Self::LastCheckpointReached,
            b"Life_Up" => Self::LifeUp,
            b"Sub Life" => Self::SubLife,
            b"Ball Off" => Self::BallOff,
            b"Extrapoint" => Self::Extrapoint,
            b"Extrapoint_Hit" => Self::ExtrapointHit,
            b"Extrapoint_Pieces" => Self::ExtrapointPieces,
            b"Counter active" => Self::CounterActive,
            b"Counter inactive" => Self::CounterInactive,
            b"Start Music" => Self::StartMusic,
            b"End Music" => Self::EndMusic,
            b"Menu_Click" => Self::MenuClick,
            b"Menu_Load" => Self::MenuLoad,
            b"Menu_Dong" => Self::MenuDong,
            b"Menu_Highscore" => Self::MenuHighscore,
            b"Trafo" => Self::Trafo,
            b"Ball_Lightning" => Self::BallLightning,
            b"Donner" => Self::Thunder,
            b"Refresh" => Self::Refresh,
            b"EnterZone" => Self::EnterZone,
            b"ExitZone" => Self::ExitZone,
            _ => return None,
        })
    }

    pub const fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::Loaded => b"Loaded",
            Self::Deleted => b"deleted",
            Self::DeletedLoadId => b"Deleted_LoadID",
            Self::DeletedAll => b"Deleted_All",
            Self::PartLoaded => b"Part_Loaded",
            Self::StartMenu => b"Start Menu",
            Self::LoadLevel => b"Load Level",
            Self::StartLevel => b"Start Level",
            Self::ResetLevel => b"Reset Level",
            Self::PauseLevel => b"Pause Level",
            Self::UnpauseLevel => b"Unpause Level",
            Self::ExitLevel => b"Exit Level",
            Self::NextLevel => b"Next Level",
            Self::Dead => b"Dead",
            Self::EndLevel => b"End Level",
            Self::ExitGame => b"Exit Game",
            Self::MouseOn => b"Mouse On",
            Self::MouseOff => b"Mouse Off",
            Self::BlendFadeIn => b"Blend FadeIn",
            Self::BlendFadeOut => b"Blend FadeOut",
            Self::TutorialReady => b"Tutorial Ready",
            Self::BallNavActivate => b"BallNav activate",
            Self::BallNavDeactivate => b"BallNav deactivate",
            Self::CamNavActivate => b"CamNav activate",
            Self::CamNavDeactivate => b"CamNav deactivate",
            Self::LevelFinish => b"Level_Finish",
            Self::GameOver => b"Game Over",
            Self::CheckpointReached => b"Checkpoint reached",
            Self::LastCheckpointReached => b"last Checkpoint reached",
            Self::LifeUp => b"Life_Up",
            Self::SubLife => b"Sub Life",
            Self::BallOff => b"Ball Off",
            Self::Extrapoint => b"Extrapoint",
            Self::ExtrapointHit => b"Extrapoint_Hit",
            Self::ExtrapointPieces => b"Extrapoint_Pieces",
            Self::CounterActive => b"Counter active",
            Self::CounterInactive => b"Counter inactive",
            Self::StartMusic => b"Start Music",
            Self::EndMusic => b"End Music",
            Self::MenuClick => b"Menu_Click",
            Self::MenuLoad => b"Menu_Load",
            Self::MenuDong => b"Menu_Dong",
            Self::MenuHighscore => b"Menu_Highscore",
            Self::Trafo => b"Trafo",
            Self::BallLightning => b"Ball_Lightning",
            Self::Thunder => b"Donner",
            Self::Refresh => b"Refresh",
            Self::EnterZone => b"EnterZone",
            Self::ExitZone => b"ExitZone",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalTarget {
    Single(u32),
    Group(u32),
    Broadcast(u32),
}

impl From<Recipient> for SignalTarget {
    fn from(recipient: Recipient) -> Self {
        match recipient {
            Recipient::Single(id) => Self::Single(id),
            Recipient::Group(id) => Self::Group(id),
            Recipient::Broadcast(class) => Self::Broadcast(class),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchedSignal {
    pub kind: Signal,
    pub target: SignalTarget,
}

impl DispatchedSignal {
    pub const fn single(kind: Signal, target: u32) -> Self {
        Self {
            kind,
            target: SignalTarget::Single(target),
        }
    }

    pub fn from_message(message: &Message) -> Option<Self> {
        Some(Self {
            kind: Signal::from_bytes(&message.kind)?,
            target: message.recipient.clone().into(),
        })
    }
}
