//! Inventory actual primitive contracts in a resource pack.
use ballance_core::resources::ResourcePack;
use std::{collections::BTreeMap, path::Path};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pack = ResourcePack::load(Path::new(
        &std::env::args().nth(1).unwrap_or("assets".into()),
    ))?;
    let mut nodes = BTreeMap::<String, serde_json::Value>::new();
    for resource in pack.entries() {
        for (&id, b) in &resource.scene.graph.behaviors {
            if let Some(guid) = b.prototype {
                let key = format!(
                    "{:08x}:{:08x}/{:x}",
                    guid[0],
                    guid[1],
                    b.version.unwrap_or(0)
                );
                let item=nodes.entry(key).or_insert_with(||serde_json::json!({"name":String::from_utf8_lossy(&resource.scene.document.objects[id as usize].name),"count":0,"resource":resource.namespace,"node":id,"in":b.input_ports.len(),"out":b.output_ports.len(),"pin":b.input_parameters.len(),"pout":b.output_parameters.len(),"local":b.local_parameters.len()}));
                item["count"] = serde_json::json!(item["count"].as_u64().unwrap() + 1);
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&nodes)?);
    Ok(())
}
