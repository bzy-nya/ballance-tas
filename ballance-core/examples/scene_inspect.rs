//! Inspect live-contract names and types without embedding resource IDs.
use ballance_core::resources::ResourcePack;
use std::path::Path;
use virtools_runtime::{assets::parameter::StoredValue, query::Query};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let assets = ResourcePack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"))?;
    for name in std::env::args().skip(1) {
        let r = assets.resource(&name)?;
        let q = Query::new(&r);
        println!("RESOURCE {name}");
        for (id, t) in &r.tables {
            println!(
                "TABLE {} {:?}",
                String::from_utf8_lossy(&r.document.objects[*id as usize].name),
                t.columns
                    .iter()
                    .map(|c| String::from_utf8_lossy(&c.name))
                    .collect::<Vec<_>>()
            );
        }
        for (id, t) in &r.tables {
            if [b"CurrentLevel".as_slice(), b"Energy", b"IngameParameter"]
                .contains(&r.document.objects[*id as usize].name.as_slice())
            {
                println!(
                    "DATA {} {:?}",
                    String::from_utf8_lossy(&r.document.objects[*id as usize].name),
                    t.rows.first()
                );
            }
        }
        for script in [
            b"Event_handler".as_slice(),
            b"Gameplay_Energy",
            b"Gameplay_Events",
        ] {
            let Ok(root) = q.script(script) else { continue };
            println!("SCRIPT {}", String::from_utf8_lossy(script));
            for &id in &q.behavior(root)?.children {
                let b = q.behavior(id)?;
                if b.prototype == Some([0x1bb23f1d, 0x17ff14b9]) {
                    for (slot, p) in b.input_parameters.iter().enumerate() {
                        let v = r.parameters.value(*p)?;
                        if let StoredValue::Manager { index, .. } = v.stored {
                            println!(
                                "DISPATCH {slot} {}",
                                String::from_utf8_lossy(&r.messages[index as usize])
                            );
                        }
                        let port = b.output_ports[slot];
                        for link in &q.behavior(root)?.links {
                            let link = &r.graph.links[link];
                            if link.source_port == Some(port) {
                                for &child in &q.behavior(root)?.children {
                                    if q.behavior(child)?
                                        .input_ports
                                        .iter()
                                        .any(|p| Some(*p) == link.destination_port)
                                    {
                                        println!(
                                            "BRANCH {}",
                                            String::from_utf8_lossy(q.name(child)?)
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
