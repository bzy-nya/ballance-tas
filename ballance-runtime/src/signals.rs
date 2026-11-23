//! Signals, readiness and delayed delivery for machine hosts.
use crate::{energy, machines::Action, scan};
use serde::{Deserialize, Serialize};

mod reactions;
pub use reactions::{ActorActivity, PortActivity, Reactions};

pub const ACTIVE: u32 = 1;
pub const WAITING: u32 = 0x40;
pub const QUEUED: u32 = 0x100000;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Destination {
    pub port: u32,
    pub owner: u32,
    pub input: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Link {
    pub id: u32,
    pub source: u32,
    pub destination: Option<Destination>,
    pub delay: i16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Output {
    pub port: u32,
    pub links: Vec<Link>,
}

pub trait Host {
    type Error;

    fn machine_error(message: &str) -> Self::Error;
    fn change_flags(&mut self, node: u32, clear: u32, set: u32) -> u32;
    fn entry_word(&self, word: usize) -> u64;
    fn ready_word(&self, word: usize) -> u64;
    fn any_live(&self, range: std::ops::Range<usize>) -> bool;
    fn pin(&self, port: u32) -> bool;
    /// Some hosts maintain output activity alongside ordinary pin state.
    fn output_word(&self, _actor: u32, _word: usize) -> Option<u64> {
        None
    }
    fn trace_unbound_flow(&self) -> bool {
        true
    }
    fn set_pin(&mut self, port: u32, value: bool);
    /// Consume an output pin if it is currently published.
    fn take_pin(&mut self, port: u32) -> bool {
        let active = self.pin(port);
        if active {
            self.set_pin(port, false);
        }
        active
    }
    /// A queued action clears its queue flag when it commits the new state.
    fn run_action(&mut self, node: u32, action: Action, queued: bool) -> Result<(), Self::Error>;
    fn run_energy(
        &mut self,
        node: u32,
        binding: energy::Binding,
    ) -> Result<Option<energy::Return>, Self::Error>;
    /// Returns false before touching state if the scene needs authored dispatch.
    fn advance_energy_frame(
        &mut self,
        _binding: energy::FrameBinding,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn advance_reward_frame(
        &mut self,
        _controller: u32,
        _step_controller: bool,
        _proximity_delay: Option<u32>,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }
    /// An outcome selects a bound scan continuation. None publishes regular outputs.
    fn run_scan(
        &mut self,
        node: u32,
        condition: scan::Condition,
    ) -> Result<Option<scan::Outcome>, Self::Error>;
    fn link(&mut self, link: u32) -> Result<(), Self::Error>;
    fn output(&mut self, node: u32, slot: usize) -> Result<(), Self::Error>;
    fn delay(&mut self, link: u32) -> &mut i32;
}

pub(crate) fn queue_delay(host: &mut impl Host, pending: &mut Vec<Link>, link: Link) {
    let delay = host.delay(link.id);
    if *delay == 0 {
        *delay = i32::from(link.delay);
    }
    if !pending.iter().any(|old| old.id == link.id) {
        pending.push(link);
    }
}
