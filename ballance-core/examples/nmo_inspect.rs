//! Inspect actual downloaded resources without executing their behavior graphs.
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use virtools_runtime::assets::geometry;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for path in std::env::args().skip(1) {
        let document = virtools_runtime::assets::nmo::Document::decode(&std::fs::read(&path)?)?;
        let resource = virtools_runtime::assets::scene::from_document(document.clone())?;
        let mut classes = BTreeMap::<u32, usize>::new();
        let mut sections = 0;
        let mut vertices = 0;
        let mut triangles = 0;
        let mut entities = 0;
        let mut digest = Sha256::new();
        for (index, object) in document.objects.iter().enumerate() {
            *classes.entry(object.class_id).or_default() += 1;
            if let Some(chunk) = &object.chunk {
                sections += chunk.sections()?.len();
            }
            if object.class_id == 32 {
                let mesh = geometry::mesh(object)?;
                vertices += mesh.positions.len();
                triangles += mesh.triangles.len();
                digest.update(b"M");
                digest.update((index as u32).to_le_bytes());
                digest.update((mesh.positions.len() as u32).to_le_bytes());
                for v in mesh.positions {
                    for c in v {
                        digest.update(c.to_le_bytes());
                    }
                }
                digest.update((mesh.triangles.len() as u32).to_le_bytes());
                for t in mesh.triangles {
                    for i in t {
                        digest.update(i.to_le_bytes());
                    }
                }
            }
            if [33, 41].contains(&object.class_id) {
                let entity = geometry::entity(object)?;
                entities += 1;
                digest.update(b"E");
                digest.update((index as u32).to_le_bytes());
                for row in entity.world_matrix {
                    for c in row {
                        digest.update(c.to_le_bytes());
                    }
                }
            }
        }
        let graph = &resource.graph;
        println!(
            "{}",
            serde_json::json!({"path":path,"engine_version":document.engine_version,
            "objects":document.objects.len(),"managers":document.managers.len(),
            "classes":classes,"identifier_blocks":sections,"vertices":vertices,"triangles":triangles,
            "entities":entities,"behaviors":graph.behaviors.len(),"links":graph.links.len(),"ports":graph.ports.len(),
            "parameters":resource.parameters.entries.len(),"tables":resource.tables.len(),
            "groups":resource.groups.len(),"attribute_types":resource.attribute_types.len(),"messages":resource.messages.len(),
            "geometry_sha256":format!("{:x}",digest.finalize())})
        );
    }
    Ok(())
}
