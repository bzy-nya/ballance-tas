#![cfg(feature = "gui")]

use ballance_client::render::{overlay, scene::SceneView};
use ballance_core::{
    Simulation, SimulationConfig,
    input::InputFrame,
    physics::DeltaTime,
    resources::ResourcePack,
    tas_support::{BmlCompatibility, sr_timer::SrTimerVersion},
};
use bevy::prelude::{Assets, Handle, Image};
#[test]
fn original_render_attributes_and_bindings_decode_across_the_installation() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let pack = ResourcePack::load(&root).unwrap();
    let (mut materials, mut textures, mut vertices) = (0, 0, 0);
    for resource in pack.entries() {
        let source = resource.scene();
        for mesh in source.meshes.values() {
            assert_eq!(mesh.uvs.len(), mesh.positions.len(), "{}", resource.path);
            assert_eq!(mesh.colors.len(), mesh.positions.len());
            assert!(mesh.normals.is_empty() || mesh.normals.len() == mesh.positions.len());
            vertices += mesh.positions.len();
        }
        for camera in source.presentation.cameras.values() {
            assert!(camera.horizontal_fov > 0. && camera.horizontal_fov < std::f32::consts::PI);
            assert!(camera.far > camera.near);
        }
        for (&id, sound) in &source.presentation.sounds {
            assert!(
                !sound.file.is_empty(),
                "{} {}",
                resource.path,
                String::from_utf8_lossy(&source.objects[id as usize].name)
            );
            assert!(sound.duration_ms >= 0. && sound.gain.is_finite());
        }
        for material in source.presentation.materials.values() {
            materials += 1;
            if let Some(id) = material.texture {
                assert_eq!(source.objects[id as usize].class, 31);
            }
        }
        for texture in source.presentation.textures.values() {
            textures += 1;
            assert!(texture.files.len() < 256);
        }
    }
    assert!(materials > 100 && textures > 100 && vertices > 100_000);
}

#[test]
fn atari_intro_overlay_displays_movie_frames_and_the_authored_bitmap_fallback() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let pack = ResourcePack::load_menu_assets(&root).unwrap();
    let bitmap = image::open(root.join("Textures/atari.bmp"))
        .unwrap()
        .into_rgba8();
    for play_movie in [true, false] {
        let mut system = ResourcePack::guest_system(&root, b"..").unwrap();
        if !play_movie {
            // An invalid movie header exercises Intro_Init's bitmap branch.
            system.files.insert(br"..\Textures\atari.avi", &[][..]);
        }
        let mut simulation = Simulation::with_hooks(
            pack.clone(),
            SimulationConfig {
                system,
                ..Default::default()
            },
            BmlCompatibility::desktop_menu(SrTimerVersion::BmlPlusA6300084),
        )
        .unwrap();
        let mut view = SceneView::new(&root).unwrap();
        let mut images = Assets::<Image>::default();
        let mut first_frame: Option<(Handle<Image>, Vec<u8>)> = None;
        let mut displayed = false;
        for _ in 0..800 {
            simulation
                .step(&InputFrame {
                    delta: DeltaTime::from_hz(120.).unwrap(),
                    state: Default::default(),
                })
                .unwrap();
            let scene = simulation.runtime_state().scene();
            let scene = scene.borrow();
            let Some(id) = scene.find_global(b"Atari-Movie", 27) else {
                continue;
            };
            if !scene.visible_2d(id).unwrap() {
                continue;
            }
            let bounds = scene.rect_2d(id).unwrap();
            let Some(image) = overlay::sprite(&scene, &mut view, &mut images, id, bounds, None)
                .and_then(|sprite| sprite.image)
            else {
                continue;
            };
            let image_data = images.get(&image).unwrap();
            assert_eq!([image_data.width(), image_data.height()], [512, 512]);
            let pixels = image_data.data.as_deref().unwrap();
            if !play_movie {
                assert!(pixels == bitmap.as_raw(), "bitmap fallback pixels differ");
                displayed = true;
                break;
            }
            if let Some((handle, first)) = &first_frame {
                assert_eq!(&image, handle);
                if pixels != first.as_slice() {
                    displayed = true;
                    break;
                }
            } else {
                assert!(pixels != bitmap.as_raw(), "movie used the static bitmap");
                first_frame = Some((image, pixels.to_vec()));
            }
        }
        assert!(
            displayed,
            "Atari intro did not display with play_movie={play_movie}: {:?}",
            view.warnings
        );
    }
}
