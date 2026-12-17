//! Regression coverage for mixed-version search workers sharing one process.
use ballance_core::{
    runtime::GameplayRuntime,
    tas_support::{BmlVersion, PlayMinionMode, ReplayFixes},
};
use ballance_tas::{
    compat::player_hotfix,
    environment::load_for_headless_runtime,
    replay::bootstrap_headless_loaded_with_fixes,
};
use std::path::Path;

#[test]
fn stable_defaults_are_scoped_to_modern_rules_playback() {
    assert_eq!(BmlVersion::default().release(), "0.3.14");
    let rules = GameplayRuntime::Rules;
    assert_eq!(
        BmlVersion::BmlPlusA6300084.default_fixes(rules),
        ReplayFixes { release_held_forces: true, lossless_turns_264: false }
    );
    assert_eq!(BmlVersion::BmlPlus034.default_fixes(rules), ReplayFixes::default());
    assert_eq!(
        BmlVersion::BmlPlusA6300084.default_fixes(GameplayRuntime::Virtools),
        ReplayFixes::default()
    );
}

#[test]
fn checkpoints_reject_mixed_bml_and_force_or_camera_settings() {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let runtime = GameplayRuntime::Rules;
    let (mut pack, config) = load_for_headless_runtime(&assets, b"..", 7, runtime).unwrap();
    player_hotfix::skip_opening(&mut pack).unwrap();
    let open = |version, fixes| {
        bootstrap_headless_loaded_with_fixes(
            pack.clone(), config.clone(), 7, runtime, PlayMinionMode::Original, version, fixes,
        )
        .unwrap().0
    };
    let modern = BmlVersion::BmlPlusA6300084;
    let stable = modern.default_fixes(runtime);
    let a = open(modern, stable);
    let checkpoint = a.checkpoint().unwrap();
    for (version, fixes) in [
        (BmlVersion::BmlPlus034, stable),
        (modern, ReplayFixes::default()),
        (modern, ReplayFixes { lossless_turns_264: true, ..stable }),
    ] {
        let mut peer = open(version, fixes);
        let start = peer.next_frame();
        assert!(peer.restore_checkpoint(&checkpoint).is_err());
        assert_eq!(peer.next_frame(), start);
        assert_eq!(peer.hooks().version(), version);
        assert_eq!(peer.hooks().replay_fixes(), fixes);
        assert!(peer.checkpoint().is_ok());
    }
    let mut compatible = open(modern, stable);
    compatible.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(compatible.next_frame(), a.next_frame());
    assert_eq!(compatible.hooks().replay_fixes(), stable);
}
