//! What the panel keeps in memory about its nodes: connected devices and commands on their way.

use super::devices::Devices;
use crate::shared::{AGENT_LEVEL, Action, Command, CommandResult};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::sync::{Notify, oneshot};

#[derive(Default)]
pub struct Live {
    pub devices: Mutex<Devices>,
    /// Exits that are being checked right now, and by how many servers.
    pub checking: Mutex<HashMap<i64, usize>>,
    commands: Mutex<Commands>,
    levels: Mutex<HashMap<i64, u32>>,
}

#[derive(Default)]
struct Commands {
    queued: HashMap<i64, Vec<Command>>,
    waiting: HashMap<String, (i64, oneshot::Sender<CommandResult>)>,
    wake: HashMap<i64, Arc<Notify>>,
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A command someone waits for. Dropping it withdraws the command.
pub struct Pending<'a> {
    live: &'a Live,
    node_id: i64,
    id: String,
    pub answer: oneshot::Receiver<CommandResult>,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut commands = lock(&self.live.commands);
        commands.waiting.remove(&self.id);
        if let Some(queue) = commands.queued.get_mut(&self.node_id) {
            queue.retain(|c| c.id != self.id);
        }
    }
}

impl Live {
    /// Remembers what a node's agent understands.
    pub fn set_level(&self, node_id: i64, level: u32) {
        lock(&self.levels).insert(node_id, level);
    }

    /// Whether a node's agent understands everything this panel may ask of it.
    pub fn is_current(&self, node_id: i64) -> bool {
        lock(&self.levels).get(&node_id).is_some_and(|l| *l >= AGENT_LEVEL)
    }

    pub fn send(&self, node_id: i64, action: Action) -> Pending<'_> {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, answer) = oneshot::channel();
        let mut commands = lock(&self.commands);
        commands.waiting.insert(id.clone(), (node_id, tx));
        commands.queued.entry(node_id).or_default().push(Command { id: id.clone(), action });
        commands.wake.entry(node_id).or_default().notify_waiters();
        Pending { live: self, node_id, id, answer }
    }

    /// Fires when a command for this node is queued.
    pub fn wake(&self, node_id: i64) -> Arc<Notify> {
        lock(&self.commands).wake.entry(node_id).or_default().clone()
    }

    pub fn take_commands(&self, node_id: i64) -> Vec<Command> {
        lock(&self.commands).queued.remove(&node_id).unwrap_or_default()
    }

    /// Hands a result to whoever is waiting. Only the node that was asked may answer.
    pub fn answer(&self, node_id: i64, id: &str, result: CommandResult) {
        let mut commands = lock(&self.commands);
        if commands.waiting.get(id).is_some_and(|(asked, _)| *asked == node_id)
            && let Some((_, waiting)) = commands.waiting.remove(id)
        {
            let _ = waiting.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_withdrawn_when_nobody_waits_and_only_its_node_may_answer() {
        let live = Live::default();
        let ok = || CommandResult { ok: true, data: Default::default(), error: None };
        drop(live.send(1, Action::RestartXray));
        assert!(live.take_commands(1).is_empty());

        let mut pending = live.send(1, Action::RestartXray);
        let id = live.take_commands(1).remove(0).id;
        live.answer(2, &id, ok());
        assert!(pending.answer.try_recv().is_err());
        live.answer(1, &id, ok());
        assert!(pending.answer.try_recv().unwrap().ok);
    }
}
