use virtools_runtime::assets::scene::SceneResource;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    for path in std::env::args().skip(1) {
        let resource = SceneResource::decode(&std::fs::read(&path)?)?;
        for (id, o) in resource
            .document
            .objects
            .iter()
            .enumerate()
            .filter(|(_, o)| [15, 18].contains(&o.class_id))
        {
            let Some(chunk) = &o.chunk else { continue };
            if let Some(bytes) = chunk.section(0x4000000)? {
                let words = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_le_bytes(*b))
                    .collect::<Vec<_>>();
                eprintln!(
                    "{path}:{id} {} header={:?}",
                    String::from_utf8_lossy(&o.name),
                    &words[..10.min(words.len())]
                );
                let mut at = 10;
                if words[7] & 128 != 0 {
                    at += 3
                }
                while at < words.len() && words[at] != 0 {
                    let size = words[at + 1] as usize;
                    eprintln!(
                        "  controller={} words={} data={:?}",
                        words[at],
                        size,
                        &words[at + 2..(at + 2 + size).min(at + 24)]
                    );
                    at += size + 2;
                }
            }
        }
    }
    Ok(())
}
