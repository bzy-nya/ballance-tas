use ballance_core::resources::ResourcePack;
const DATA: &[u8] = include_bytes!("../../fixtures/assets/two-nodes.nmo");
fn files(names: &[&str]) -> Vec<(String, Vec<u8>)> {
    names
        .iter()
        .map(|name| ((*name).into(), DATA.to_vec()))
        .collect()
}
#[test]
fn pack_rejects_ambiguous_names_and_paths_before_using_them() {
    for names in [
        vec!["../base.cmo"],
        vec!["/base.cmo"],
        vec!["C:\\base.cmo"],
        vec!["a/base.cmo", "b/BASE.nmo"],
    ] {
        assert!(ResourcePack::decode(files(&names)).is_err(), "{names:?}");
    }
    let pack = ResourcePack::decode(files(&["Scene/base.cmo"])).unwrap();
    assert!(pack.resource("other/base.cmo").is_err());
    assert!(pack.resource("absent").is_err());
    assert!(pack.resource("scene\\BASE.cmo").is_ok());
}
#[test]
fn pack_identity_hashes_supplied_bytes_and_is_independent_of_input_order() {
    let a = ResourcePack::decode(files(&["3D Entities/Balls.nmo", "base.cmo"])).unwrap();
    let b = ResourcePack::decode(files(&["base.cmo", "3D Entities/Balls.nmo"])).unwrap();
    let identity = a.identity("fixture", "fixture");
    assert_eq!(identity, b.identity("fixture", "fixture"));
    assert_eq!(identity.assets.len(), 2);
    for hash in identity.assets.values() {
        // Independent shasum of the fixed fixture, not copied from the loader.
        assert_eq!(
            hash,
            "6b64dfe6a4173e684533d14dfc0416d156f6eab37b977dca83ca17900dfdf152"
        );
    }
}

#[test]
fn preparations_are_private_atomic_and_recorded_in_identity() {
    let original = ResourcePack::decode(files(&["base.cmo"])).unwrap();
    let mut prepared = original.clone();
    let old_name = original.resource("base").unwrap().document.objects[0]
        .name
        .clone();
    prepared
        .prepare("base", "test host edit", |scene| {
            scene.document.objects[0].name = b"prepared".to_vec();
            Ok(())
        })
        .unwrap();
    assert_eq!(
        original.resource("base").unwrap().document.objects[0].name,
        old_name
    );
    assert_eq!(
        prepared.resource("base").unwrap().document.objects[0].name,
        b"prepared"
    );
    let before = prepared.identity("fixture", "fixture");
    assert_eq!(
        before.assets,
        original.identity("fixture", "fixture").assets
    );
    assert_eq!(
        before.settings["resource_preparations:base.cmo"],
        "[\"test host edit\"]"
    );
    assert!(
        prepared
            .prepare("base", "failed edit", |scene| {
                scene.document.objects[0].name.clear();
                Err(ballance_core::Error("test error".into()))
            })
            .is_err()
    );
    assert_eq!(prepared.identity("fixture", "fixture"), before);
    assert_eq!(
        prepared.resource("base").unwrap().document.objects[0].name,
        b"prepared"
    );
}
