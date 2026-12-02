pub use ballance_core::resources::player_hotfix::skip_opening;
use ballance_core::{Result, resources::ResourcePack};
#[cfg(feature = "virtools")]
use virtools_runtime::query::Query;

#[cfg(feature = "virtools")]
pub(crate) fn bypass_screen_mode_test(pack: &mut ResourcePack) -> Result<()> {
    // Player 0.3.3 (0x407d50–0x408035) removes Delayer -> Change
    // ScreenMode and redirects both Time Settings outputs to its target.
    pack.prepare_original(
        "base",
        "Player 0.3.3 bypasses the 640x480 resolution test",
        |scene| {
            let q = Query::new(scene);
            let root = q.script(b"Default Level")?;
            let graph = q.graph(root, b"Synch to Screen")?;
            let children = &q.behavior(graph)?.children;
            let child = |name| {
                q.unique(
                    children
                        .iter()
                        .copied()
                        .filter(|&id| q.name(id).is_ok_and(|n| n == name)),
                    "screen synchronization behavior",
                )
            };
            let output = |node| {
                q.behavior(node)?
                    .output_ports
                    .first()
                    .copied()
                    .ok_or_else(|| {
                        ballance_core::Error("missing Player screen synchronization output".into())
                    })
            };
            let iterator = child(b"Iterator If".as_slice())?;
            let delayer = child(b"Delayer".as_slice())?;
            let delay_output = output(delayer)?;
            let screen_mode = q.next_named(graph, delay_output, b"TT Change ScreenMode")?;
            let delayed = q.link_to(graph, delay_output, screen_mode)?;
            let destination = scene.graph.links[&delayed].destination_port;
            let mut redirected = Vec::new();
            for &timer in children
                .iter()
                .filter(|&&node| q.name(node).is_ok_and(|n| n == b"Time Settings"))
            {
                redirected.push(q.link_to(graph, output(timer)?, iterator)?);
            }
            if redirected.len() != 2 || destination.is_none() {
                return Err(ballance_core::Error(
                    "invalid Player screen synchronization graph".into(),
                ));
            }
            scene
                .graph
                .behaviors
                .get_mut(&graph)
                .unwrap()
                .links
                .retain(|&link| link != delayed);
            scene.graph.links.remove(&delayed);
            for link in redirected {
                scene.graph.links.get_mut(&link).unwrap().destination_port = destination;
            }
            Ok(())
        },
    )
}

#[cfg(not(feature = "virtools"))]
pub(crate) fn bypass_screen_mode_test(_pack: &mut ResourcePack) -> Result<()> {
    Err(ballance_core::Error(
        "Env_A screen mode hotfix requires the ballance-tas/virtools feature".into(),
    ))
}
