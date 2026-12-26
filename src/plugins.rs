//! (placeholder)
use crate::{config::Config, event::{Event, EventRef}, store::Store, util::Key32};
pub enum Decision { Next, Accept, Reject(String), Shadow }
pub struct Plugins;
impl Plugins {
    pub fn new(_: &Config, _: &Store) -> Result<Self, String> { Ok(Plugins) }
    pub fn filters_reads(&self) -> bool { false }
    pub fn visible(&self, _: EventRef, _: &[Key32]) -> bool { true }
    pub fn write(&self, _: &Event, _: Option<std::net::IpAddr>, _: &[Key32]) -> Decision { Decision::Next }
    pub fn stored(&self, _: &Event) {}
}
pub fn start(_: &std::sync::Arc<crate::app::App>) {}
