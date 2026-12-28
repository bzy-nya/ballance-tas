//! Inspect a source map before conversion, including its object table and collision geometry.
use serde_json::json;
use std::{
    env, fs,
    io::{BufWriter, Write},
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().collect();
    if args.len() != 3
        || !std::path::Path::new(&args[2])
            .extension()
            .is_some_and(|s| s == "json")
    {
        return Err("map_dump LEVEL.nmo OUT.json".into());
    }
    let s = virtools_runtime::assets::scene::decode(&fs::read(&args[1])?)?;
    let mut md = serde_json::Map::new();
    for (k, m) in &s.meshes {
        md.insert(
            k.to_string(),
            json!([m.positions, m.triangles, m.materials, m.material_indices]),
        );
    }
    let meta = json!({
      "objects":s.objects.iter().map(|o|(&o.name,o.class)).collect::<Vec<_>>(),
      "groups":s.groups,
      "entities":s.entities,
      "meshes":md,
      "owners":s.owners,
      "attributes":s.attribute_types,
    });
    println!(
        "{} objects, {} groups, {} entities, {} meshes",
        s.objects.len(),
        s.groups.len(),
        s.entities.len(),
        s.meshes.len()
    );
    let mut out = BufWriter::new(fs::File::create(&args[2])?);
    serde_json::to_writer(&mut out, &meta)?;
    out.flush()?;
    Ok(())
}
