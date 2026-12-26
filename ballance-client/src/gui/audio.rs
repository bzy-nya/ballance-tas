//! Device playback follows the runtime's transport state; it never advances
//! game timers and is muted while rebuilding a seek.
use super::{Gui, ReplaySource};
use bevy::{
    audio::{PlaybackMode, Volume},
    prelude::*,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

#[derive(Default)]
pub struct AudioView {
    sources: HashMap<PathBuf, Handle<AudioSource>>,
    instances: HashMap<u32, Instance>,
    revision: u64,
}
struct Instance {
    entity: Entity,
    path: PathBuf,
    looping: bool,
    last_position_ms: f32,
    fade_total_ms: Option<f32>,
}
#[derive(Component)]
pub(super) struct Transient {
    gain: f32,
    pitch: f32,
}
impl AudioView {
    pub fn forget_sources(&mut self) {
        self.sources.clear();
    }
}
pub fn sync<R: ReplaySource>(
    trace: Option<Res<super::trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut commands: Commands,
    mut sources: ResMut<Assets<AudioSource>>,
    mut sinks: Query<(&mut PlaybackSettings, Option<&mut AudioSink>), Without<Transient>>,
    mut transients: Query<
        (
            Entity,
            &Transient,
            &mut PlaybackSettings,
            Option<&mut AudioSink>,
        ),
        With<Transient>,
    >,
) {
    let _span = trace.as_deref().and_then(|t| t.span("audio"));
    let (starts, voices) = g
        .player
        .as_mut()
        .map(|p| {
            let starts = if p.presentation.is_some() {
                p.audio.take_confirmed_starts()
            } else {
                p.audio.take_starts()
            };
            (starts, p.audio.take_instances())
        })
        .unwrap_or_default();
    if g.audio.revision != g.revision || g.player.as_ref().is_none_or(|p| !p.has_simulation()) {
        for (_, instance) in g.audio.instances.drain() {
            commands.entity(instance.entity).despawn();
        }
        for (entity, _, _, _) in &transients {
            commands.entity(entity).despawn();
        }
        g.audio.revision = g.revision;
    }
    let Some(p) = &g.player else {
        return;
    };
    let Some(shared) = p.presentation_scene() else {
        return;
    };
    let scene = shared.borrow();
    let enabled = p.playing && !p.starting && p.seek_target.is_none() && p.error.is_none();
    let speed = p.speed as f32;
    let sounds = scene
        .sounds
        .iter()
        .filter(|(_, sound)| sound.playing && !sound.file.is_empty())
        .map(|(&id, s)| (id, s.clone()))
        .collect::<Vec<_>>();
    let mut retained = HashSet::new();
    for (_, transient, mut settings, mut sink) in &mut transients {
        sync_voice(
            &mut settings,
            sink.as_deref_mut(),
            Volume::Linear(transient.gain * g.volume),
            (transient.pitch * speed).max(0.01),
            !enabled,
        );
    }
    for (id, sound) in sounds {
        retained.insert(id);
        let basename = sound
            .file
            .rsplit(|&b| b == b'/' || b == b'\\')
            .next()
            .unwrap_or_default();
        let path = g
            .options
            .assets
            .join("Sounds")
            .join(String::from_utf8_lossy(basename).as_ref());
        let restart = g.audio.instances.get(&id).is_some_and(|instance| {
            starts.contains_key(&id)
                || instance.path != path
                || instance.looping != sound.looping
                || (sound.position_ms + 1. < instance.last_position_ms && !sound.looping)
        });
        if restart {
            if let Some(instance) = g.audio.instances.remove(&id) {
                commands.entity(instance.entity).despawn();
            }
        }
        if !g.audio.instances.contains_key(&id) && enabled {
            let handle = source(&mut g, &path, &mut sources);
            if let Some(handle) = handle {
                let entity = commands
                    .spawn((
                        AudioPlayer::new(handle),
                        PlaybackSettings {
                            mode: if sound.looping {
                                PlaybackMode::Loop
                            } else {
                                PlaybackMode::Once
                            },
                            volume: Volume::Linear(sound.gain.max(0.) * g.volume),
                            speed: (sound.pitch * speed).max(0.01),
                            paused: sound.paused,
                            start_position: (!sound.looping && !starts.contains_key(&id)).then(
                                || Duration::from_secs_f32((sound.position_ms / 1000.).max(0.)),
                            ),
                            ..default()
                        },
                    ))
                    .id();
                g.audio.instances.insert(
                    id,
                    Instance {
                        entity,
                        path,
                        looping: sound.looping,
                        last_position_ms: sound.position_ms,
                        fade_total_ms: sound.fade_out_ms,
                    },
                );
            }
        }
        let volume = g.volume;
        if let Some(instance) = g.audio.instances.get_mut(&id) {
            let fade = if let Some(remaining) = sound.fade_out_ms {
                let total = instance.fade_total_ms.get_or_insert(remaining);
                if remaining > *total {
                    *total = remaining;
                }
                if *total > 0. {
                    (remaining / *total).clamp(0., 1.)
                } else {
                    0.
                }
            } else {
                instance.fade_total_ms = None;
                1.
            };
            if let Ok((mut settings, mut sink)) = sinks.get_mut(instance.entity) {
                // Starts, restarts and seek revisions establish transport.
                // Device position has a different clock (and does not wrap
                // with runtime loops). Per-frame try_seek blocks waiting
                // for the audio thread and can stall the whole replay.
                sync_voice(
                    &mut settings,
                    sink.as_deref_mut(),
                    Volume::Linear(sound.gain.max(0.) * volume * fade),
                    (sound.pitch * speed).max(0.01),
                    !enabled || sound.paused,
                );
            }
            instance.last_position_ms = sound.position_ms;
        }
    }
    let removed = g
        .audio
        .instances
        .keys()
        .filter(|id| !retained.contains(id))
        .copied()
        .collect::<Vec<_>>();
    for id in removed {
        if let Some(instance) = g.audio.instances.remove(&id) {
            commands.entity(instance.entity).despawn();
        }
    }
    // A clip can start and finish entirely between two GUI frames. Preserve
    // its attack instead of discarding it because the final state is stopped.
    if enabled {
        let short_starts = starts
            .into_iter()
            .filter(|(id, s)| !retained.contains(id) && !s.looping)
            .map(|(_, s)| s);
        for sound in voices.into_iter().chain(short_starts) {
            if sound.file.is_empty() {
                continue;
            }
            let basename = sound
                .file
                .rsplit(|&b| b == b'/' || b == b'\\')
                .next()
                .unwrap_or_default();
            let path = g
                .options
                .assets
                .join("Sounds")
                .join(String::from_utf8_lossy(basename).as_ref());
            if let Some(handle) = source(&mut g, &path, &mut sources) {
                commands.spawn((
                    AudioPlayer::new(handle),
                    PlaybackSettings {
                        mode: PlaybackMode::Despawn,
                        volume: Volume::Linear(sound.gain.max(0.) * g.volume),
                        speed: (sound.pitch * speed).max(0.01),
                        ..default()
                    },
                    Transient {
                        gain: sound.gain.max(0.),
                        pitch: sound.pitch,
                    },
                ));
            }
        }
    }
}
fn sync_voice(
    settings: &mut Mut<'_, PlaybackSettings>,
    sink: Option<&mut AudioSink>,
    volume: Volume,
    speed: f32,
    paused: bool,
) {
    if settings.volume != volume {
        settings.volume = volume;
    }
    if settings.speed != speed {
        settings.speed = speed;
    }
    if settings.paused != paused {
        settings.paused = paused;
    }
    if let Some(sink) = sink {
        if sink.volume() != volume {
            sink.set_volume(volume);
        }
        if sink.speed() != speed {
            sink.set_speed(speed);
        }
        if sink.is_paused() != paused {
            if paused {
                sink.pause();
            } else {
                sink.play();
            }
        }
    }
}

fn source<R: ReplaySource>(
    g: &mut Gui<R>,
    path: &PathBuf,
    sources: &mut Assets<AudioSource>,
) -> Option<Handle<AudioSource>> {
    if let Some(handle) = g.audio.sources.get(path) {
        return Some(handle.clone());
    }
    // The asset loader already mounted these immutable bytes off the UI
    // thread. Share them with Bevy instead of opening the WAV again on its
    // first collision, music transition or respawn.
    let bytes = g
        .player
        .as_ref()
        .and_then(|p| p.presentation_scene())
        .and_then(|shared| {
            let scene = shared.borrow();
            scene
                .system
                .file(path.file_name()?.to_string_lossy().as_bytes())
        });
    match bytes {
        Some(bytes) => {
            let handle = sources.add(AudioSource { bytes });
            g.audio.sources.insert(path.clone(), handle.clone());
            Some(handle)
        }
        None => {
            let message = format!("Audio is not mounted: {}", path.display());
            if !g.view.warnings.contains(&message) {
                g.view.warnings.push(message);
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_recording::TestRecording as Recording;
    type Gui = super::Gui<Recording>;
    type Player = crate::player::Player<Recording>;
    use crate::gui::Options;
    use ballance_core::{SimulationConfig, resources::ResourcePack};
    use ballance_host::scene::media::{Sound, SoundInstance};
    use bevy::audio::Decodable;

    #[test]
    fn audio_sources_share_mounted_bytes_without_opening_host_files() {
        let bytes: std::sync::Arc<[u8]> =
            include_bytes!("../../../assets/Sounds/Hit_Wood_Stone.wav")
                .as_slice()
                .into();
        let pack = ResourcePack::empty_native(["test", "Level_01"]);
        let mut config = SimulationConfig {
            entry_resource: "test".into(),
            ..default()
        };
        config
            .system
            .files
            .insert(b"../Sounds/Hit_Wood_Stone.wav", bytes.clone());
        config.system.search_paths.push(b"../Sounds".to_vec());
        let mut player = Player::new(pack, config);
        player.restart(false).unwrap();
        let mut gui = Gui::empty(Options::default());
        gui.player = Some(player);
        let path = PathBuf::from("/no-host-files/Hit_Wood_Stone.wav");
        let mut assets = Assets::<AudioSource>::default();
        let handle = source(&mut gui, &path, &mut assets).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &assets.get(&handle).unwrap().bytes,
            &bytes
        ));
        assert_eq!(source(&mut gui, &path, &mut assets).unwrap(), handle);
        assert_eq!(assets.len(), 1);
        assert!(gui.view.warnings.is_empty());
    }

    #[test]
    fn loading_a_level_does_not_play_the_silent_music_preloads() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let (pack, config) = ballance_core::resources::load(&root, b"..").unwrap();
        for mode in [crate::player::Mode::Game, crate::player::Mode::Replay] {
            let mut p = Player::new(pack.clone(), config.clone());
            p.fixture.mode = mode;
            if mode == crate::player::Mode::Replay {
                p = p.with_replay_skip_opening().unwrap();
                p.movie = Some(
                    Recording::decode(
                        &std::fs::read(root.join("../fixtures/tas/HS01_37c3b04d633b.tas")).unwrap(),
                    )
                    .unwrap(),
                );
            }
            p.restart(true).unwrap();
            let mut g = Gui::empty(Options {
                assets: root.clone(),
                ..Default::default()
            });
            g.player = Some(p);
            let mut app = App::new();
            app.insert_non_send(g)
                .init_resource::<Assets<AudioSource>>()
                .add_systems(Update, sync::<Recording>);
            let mut reached = false;
            for _ in 0..400 {
                {
                    let mut g = app.world_mut().non_send_mut::<Gui>();
                    let p = g.player.as_mut().unwrap();
                    p.update(17., &Default::default(), Duration::from_millis(100));
                    assert!(p.error.is_none(), "{:?}", p.error);
                }
                app.update();
                let mut query = app
                    .world_mut()
                    .query_filtered::<(&AudioPlayer, &PlaybackSettings), With<Transient>>();
                let g = app.world().non_send::<Gui>();
                for (player, settings) in query.iter(app.world()) {
                    let path = g
                        .audio
                        .sources
                        .iter()
                        .find(|(_, handle)| **handle == player.0)
                        .unwrap()
                        .0;
                    assert!(
                        !path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("Music_")
                            || settings.volume == Volume::Linear(0.),
                        "silent preload became audible: {}",
                        path.display()
                    );
                }
                if g.player.as_ref().unwrap().cursor >= 200 {
                    reached = true;
                    break;
                }
            }
            assert!(reached, "{mode:?} level startup did not finish");
        }
    }

    #[test]
    fn finished_overlapping_hits_reach_the_audio_device_queue_and_obey_transport() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ResourcePack::empty_native(["test", "Level_01"]);
        let mut config = SimulationConfig {
            entry_resource: "test".into(),
            ..Default::default()
        };
        config.system.files.insert(
            b"../Sounds/Hit_Wood_Stone.wav",
            include_bytes!("../../../assets/Sounds/Hit_Wood_Stone.wav").as_slice(),
        );
        config.system.search_paths.push(b"../Sounds".to_vec());
        let mut p = Player::new(pack, config);
        p.restart(true).unwrap();
        p.starting = false;
        p.speed = 1.5;
        let mut hit = Sound::default();
        assert!(hit.load_wave(
            b"Hit_Wood_Stone.wav".to_vec(),
            &std::fs::read(root.join("Sounds/Hit_Wood_Stone.wav")).unwrap(),
        ));
        hit.playing = true;
        hit.gain = 0.4;
        hit.pitch = 1.2;
        let voice = SoundInstance {
            source: 1,
            sound: hit,
            background: true,
            attached: None,
            position: [0.; 3],
            direction: [0.; 3],
            age_ms: 0.,
        };
        p.audio.observe_instances(&[voice.clone(), voice], 4., true);
        p.audio.observe_instances(&[], 1000., true);
        let mut g = Gui::empty(Options {
            assets: root,
            ..Default::default()
        });
        g.player = Some(p);
        g.volume = 0.5;
        let mut app = App::new();
        app.insert_non_send(g)
            .init_resource::<Assets<AudioSource>>()
            .add_systems(Update, sync::<Recording>);
        app.update();
        let mut query = app.world_mut().query::<(&AudioPlayer, &PlaybackSettings)>();
        let voices = query.iter(app.world()).collect::<Vec<_>>();
        assert_eq!(
            voices.len(),
            2,
            "overlapping hits need independent device voices"
        );
        for (source, settings) in voices {
            let decoded = app
                .world()
                .resource::<Assets<AudioSource>>()
                .get(&source.0)
                .unwrap();
            assert!(
                decoded.decoder().any(|sample| sample.abs() > 0.001),
                "the original hit must decode into audible samples"
            );
            assert!(matches!(settings.mode, PlaybackMode::Despawn));
            assert_eq!(settings.volume, Volume::Linear(0.2));
            assert!((settings.speed - 1.8).abs() < 0.0001);
            assert!(!settings.paused);
            assert!(settings.start_position.is_none(), "preserve the attack");
        }
        app.world_mut()
            .non_send_mut::<Gui>()
            .player
            .as_mut()
            .unwrap()
            .pause();
        app.update();
        assert!(query.iter(app.world()).all(|(_, settings)| settings.paused));
        app.world_mut().non_send_mut::<Gui>().revision += 1;
        app.update();
        assert_eq!(
            query.iter(app.world()).count(),
            0,
            "restart must clear old voices"
        );
    }

    #[test]
    fn ogg_vorbis_from_resource_pack_decodes_to_audible_samples() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ballance_core::resources::media_pack::MediaPack::open(&root)
            .unwrap()
            .expect("assets/runtime/resource.pack must exist");
        for name in ["Sounds/Hit_Wood_Stone.wav", "Sounds/Music_Theme_1_1.wav"] {
            let entry = pack.get(name).unwrap();
            let bytes: std::sync::Arc<[u8]> = pack.read_bytes(entry).unwrap().into();
            assert_eq!(&bytes[..4], b"OggS", "{name} should be encoded as Ogg Vorbis");
            let mut sound = Sound::default();
            assert!(sound.load_wave(name.as_bytes().to_vec(), &bytes));
            assert!(sound.duration_ms > 0.0, "{name} should report positive duration");
            let source = AudioSource { bytes };
            assert!(
                source.decoder().take(8192).any(|sample| sample.abs() > 0.001),
                "{name} must decode into audible PCM samples via Bevy/rodio"
            );
        }
    }
}
