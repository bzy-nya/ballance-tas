//! Signal subscriptions for scope entry and child eligibility.
use super::{ACTIVE, Link, Output, WAITING};
use std::{ops::Range, sync::Arc};

#[derive(Debug, Default)]
pub(crate) struct Scope {
    pub entries: Range<usize>,
    pub children: Range<usize>,
}

#[derive(Debug)]
pub struct Reactions {
    pub(crate) scopes: Vec<Scope>,
    ports: Vec<Vec<usize>>,
    actors: Vec<Option<usize>>,
    entry_words: usize,
    actor_words: usize,
    publications: Vec<Range<usize>>,
    port_words: usize,
}

fn words(start: &mut usize, actions: usize) -> Range<usize> {
    let end = *start + actions.div_ceil(64);
    let range = *start..end;
    *start = end;
    range
}

impl Reactions {
    pub(crate) fn from_slices<'a>(
        slots: usize,
        tables: impl IntoIterator<Item = (&'a [u32], &'a [Link])>,
    ) -> Self {
        let mut layout = Self {
            scopes: Vec::new(),
            ports: vec![Vec::new(); slots],
            actors: vec![None; slots],
            entry_words: 0,
            actor_words: 0,
            publications: Vec::new(),
            port_words: 0,
        };
        for (ready, subscriptions) in tables {
            let entries = words(&mut layout.entry_words, subscriptions.len());
            let children = words(&mut layout.actor_words, ready.len());
            for (i, link) in subscriptions.iter().enumerate() {
                layout.ports[link.source as usize].push(entries.start * 64 + i);
            }
            for (i, &actor) in ready.iter().enumerate() {
                layout.actors[actor as usize] = Some(children.start * 64 + i);
            }
            layout.scopes.push(Scope { entries, children });
        }
        layout.port_words = layout.entry_words;
        layout
    }

    pub(crate) fn bind_outputs(&mut self, publications: &[Vec<Output>]) {
        for outputs in publications {
            let range = if outputs.len() > 1 {
                let range = words(&mut self.port_words, outputs.len());
                for (channel, output) in outputs.iter().enumerate() {
                    self.ports[output.port as usize].push(range.start * 64 + channel);
                }
                range
            } else {
                0..0
            };
            self.publications.push(range);
        }
    }
}

#[derive(Debug)]
pub struct PortActivity {
    layout: Arc<Reactions>,
    pub words: Vec<u64>,
}
impl PortActivity {
    pub fn new(layout: Arc<Reactions>) -> Self {
        let words = vec![0; layout.port_words];
        Self { layout, words }
    }

    pub fn signal(&mut self, port: u32, on: bool) {
        for &slot in &self.layout.ports[port as usize] {
            update(&mut self.words, slot, on);
        }
    }

    pub fn output_word(&self, actor: u32, word: usize) -> u64 {
        self.words[self.layout.publications[actor as usize].start + word]
    }
}

#[derive(Debug)]
pub struct ActorActivity {
    layout: Arc<Reactions>,
    pub ready: Vec<u64>,
    pub live: Vec<u64>,
}
impl ActorActivity {
    pub fn new(layout: Arc<Reactions>) -> Self {
        let ready = vec![0; layout.actor_words];
        let live = ready.clone();
        Self {
            layout,
            ready,
            live,
        }
    }

    pub fn signal(&mut self, actor: u32, old: u32, new: u32) {
        if let Some(slot) = self.layout.actors[actor as usize] {
            if (old ^ new) & ACTIVE != 0 {
                update(&mut self.ready, slot, new & ACTIVE != 0);
            }
            let live = new & (ACTIVE | WAITING) != 0;
            if live != (old & (ACTIVE | WAITING) != 0) {
                update(&mut self.live, slot, live);
            }
        }
    }
}

fn update(words: &mut [u64], slot: usize, on: bool) {
    let word = &mut words[slot / 64];
    let bit = 1 << (slot % 64);
    *word = if on { *word | bit } else { *word & !bit };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriptions_keep_fanout_and_waiting_distinct_across_words() {
        let children: Vec<_> = (1..=65).collect();
        let entries: Vec<_> = (0..65)
            .map(|id| Link {
                id,
                source: if id == 0 || id == 64 { 66 } else { 67 },
                destination: None,
                delay: 0,
            })
            .collect();
        let layout = Arc::new(Reactions::from_slices(
            68,
            [(children.as_slice(), entries.as_slice())],
        ));
        let mut ports = PortActivity::new(layout.clone());
        ports.signal(66, true);
        assert_eq!(ports.words, [1, 1]);
        ports.signal(66, false);
        assert_eq!(ports.words, [0, 0]);

        let mut actors = ActorActivity::new(layout.clone());
        actors.signal(65, 0, ACTIVE);
        assert_eq!(actors.ready, [0, 1]);
        assert_eq!(actors.live, [0, 1]);
        actors.signal(65, ACTIVE, WAITING);
        assert_eq!(actors.ready, [0, 0]);
        assert_eq!(actors.live, [0, 1]);
        actors.signal(65, WAITING, 0);
        assert_eq!(actors.live, [0, 0]);
    }

    #[test]
    fn active_outputs_keep_channel_order_across_words() {
        let mut layout = Reactions::from_slices(70, []);
        let outputs = (0..65)
            .map(|port| Output {
                port,
                links: vec![],
            })
            .collect();
        layout.bind_outputs(&[outputs]);
        let mut ports = PortActivity::new(Arc::new(layout));
        ports.signal(63, true);
        ports.signal(64, true);
        assert_eq!(ports.output_word(0, 0), 1 << 63);
        assert_eq!(ports.output_word(0, 1), 1);
        ports.signal(63, false);
        assert_eq!(ports.output_word(0, 0), 0);
        assert_eq!(ports.output_word(0, 1), 1);
    }
}
