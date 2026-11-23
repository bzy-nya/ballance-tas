//! Inspect graph hierarchy and parameter provenance, without executing it.
use virtools_runtime::assets::{parameter::Parameter, scene::SceneResource};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let r = SceneResource::decode(&std::fs::read(&args[0])?)?;
    fn dump(r: &SceneResource, id: u32, depth: usize) {
        let b = &r.graph.behaviors[&id];
        println!(
            "{}{} {} {:?} flags={:x} inputs={:?} outputs={:?}",
            " ".repeat(depth),
            id,
            String::from_utf8_lossy(&r.document.objects[id as usize].name),
            b.prototype,
            b.flags,
            b.input_ports,
            b.output_ports
        );
        if let Some(target) = b.target {
            println!(
                "{}  target {target} {:?}",
                " ".repeat(depth),
                r.parameters.value(target)
            );
        }
        for (label, pins) in [
            ("in", &b.input_parameters),
            ("out", &b.output_parameters),
            ("local", &b.local_parameters),
        ] {
            for (slot, pin) in pins.iter().enumerate() {
                let mut source = *pin;
                let mut path = vec![source];
                while let Some(Parameter::Input {
                    source: Some(s), ..
                }) = r.parameters.entries.get(&source)
                {
                    source = *s;
                    path.push(source);
                    if path.len() > 50 {
                        break;
                    }
                }
                println!(
                    "{}  {label}{slot} {} {:?} {} {:?}",
                    " ".repeat(depth),
                    String::from_utf8_lossy(&r.document.objects[*pin as usize].name),
                    path,
                    String::from_utf8_lossy(&r.document.objects[source as usize].name),
                    r.parameters.value(*pin)
                );
            }
        }
        for &link in &b.links {
            let l = &r.graph.links[&link];
            let endpoint = |port: Option<u32>| {
                port.map(|port| {
                    r.graph
                        .behaviors
                        .iter()
                        .find_map(|(&node, b)| {
                            [("in", &b.input_ports), ("out", &b.output_ports)]
                                .into_iter()
                                .find_map(|(kind, ports)| {
                                    ports.iter().position(|p| *p == port).map(|slot| {
                                        format!(
                                            "{node} {} {kind}{slot}",
                                            String::from_utf8_lossy(
                                                &r.document.objects[node as usize].name
                                            )
                                        )
                                    })
                                })
                        })
                        .unwrap_or_else(|| format!("unknown port {port}"))
                })
            };
            println!(
                "{}  link {link} {:?} -> {:?} delay={}",
                " ".repeat(depth),
                endpoint(l.source_port),
                endpoint(l.destination_port),
                l.initial_delay
            );
        }
        for child in &b.children {
            dump(r, *child, depth + 1)
        }
    }
    for (&id, b) in &r.graph.behaviors {
        let name = String::from_utf8_lossy(&r.document.objects[id as usize].name);
        if args.get(1).is_some_and(|pattern| name == *pattern) {
            dump(&r, id, 0);
        }
        if args.len() == 1 && b.prototype.is_none() {
            println!("{id}: {name}")
        }
    }
    Ok(())
}
