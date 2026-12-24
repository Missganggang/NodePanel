//! Keeps the agents at the panel's own version.

use super::{
    App,
    error::{ApiResult, bad},
    live::lock,
    nodes,
};
use crate::{VERSION, shared::Action, util::now, xray::release::is_older};
use anyhow::Result;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tracing::info;

/// How long an update can take until its outcome shows.
const UNDER_WAY: i64 = 180;
/// After a try that did not work out.
const PAUSE: i64 = 3600;

/// Gives a server the panel's version of the agent, and returns the server's name. Xray and the
/// connections of customers are interrupted for a few seconds.
pub async fn update(app: &App, id: i64) -> ApiResult<String> {
    let settings = app.settings();
    let node = app.db.call(move |db| Ok(nodes::get(db, &settings, id, now())?)).await?;
    let agent = node.status.map(|s| s.agent).filter(|a| !a.os.is_empty()).ok_or_else(|| {
        bad("node_silent", "This server has not reported yet. Please try again in a few seconds.")
    })?;
    let (_, sha256) = app.programs.read(&agent.os, &agent.arch).await?;
    app.command(id, Action::UpgradeAgent { sha256 }, Duration::from_secs(120)).await?;
    Ok(node.name)
}

/// What matters about a server here.
struct Server<'a> {
    id: i64,
    online: bool,
    /// Of its agent, as far as that is known.
    version: &'a str,
}

impl Server<'_> {
    fn is_old(&self) -> bool {
        !self.version.is_empty() && is_older(self.version, VERSION)
    }
}

/// The server whose turn it is. `tried` has the time at which an update of each began. Nobody else
/// has a turn while one of these is away: if the new version does not work, it is only one server
/// that is down.
fn next(servers: &[Server], tried: &mut HashMap<i64, i64>, at: i64) -> Option<i64> {
    let back = |s: &Server| s.online && !s.is_old();
    tried.retain(|id, _| servers.iter().any(|s| s.id == *id && !back(s)));
    let since = |s: &Server| tried.get(&s.id).map(|begin| at - begin);
    if servers.iter().any(|s| since(s).is_some_and(|t| !s.online || t < UNDER_WAY)) {
        return None;
    }
    let due = |s: &&Server| s.online && s.is_old() && since(s).is_none_or(|t| t >= PAUSE);
    servers.iter().find(due).map(|s| s.id)
}

/// Updates every connected server that has an older agent, one after the other.
pub async fn update_all(app: &Arc<App>) -> Result<()> {
    let settings = app.settings();
    if !settings.update_agents {
        return Ok(());
    }
    let at = now();
    let nodes = app.db.call(move |db| nodes::list(db, &settings, at)).await?;
    let servers: Vec<Server> = nodes
        .iter()
        .map(|n| Server {
            id: n.id,
            online: n.state == "online",
            version: n.status.as_ref().map_or("", |s| &s.agent.version),
        })
        .collect();
    let id = {
        let mut tried = lock(&app.agent_updates);
        let Some(id) = next(&servers, &mut tried, at) else { return Ok(()) };
        tried.insert(id, at);
        id
    };
    let app = app.clone();
    tokio::spawn(async move {
        match update(&app, id).await {
            Ok(name) => info!("updated the agent on {name}"),
            Err(e) => info!("cannot update the agent on server {id}: {e}"),
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_that_does_not_work_stops_at_the_first_server() {
        let servers = |states: [(bool, &'static str); 3]| -> Vec<Server<'static>> {
            let all = (1..).zip(states);
            all.map(|(id, (online, version))| Server { id, online, version }).collect()
        };
        const OLD: &str = "0.0.1";
        let mut tried = HashMap::new();
        let mut turn = |states, at| {
            let id = next(&servers(states), &mut tried, at);
            tried.extend(id.map(|id| (id, at)));
            id
        };
        // The first one is offline, and what has never reported is not known to be old.
        assert_eq!(turn([(false, OLD), (true, OLD), (true, "")], 0), Some(2));
        // It is about to start again, and does not come back.
        let all_old = [(true, OLD); 3];
        assert_eq!(turn(all_old, 60), None);
        let away = [(true, OLD), (false, OLD), (true, OLD)];
        assert_eq!((turn(away, 120), turn(away, PAUSE * 9)), (None, None));
        // Somebody repairs it, and the next one has its turn.
        let repaired = [(true, OLD), (true, VERSION), (true, OLD)];
        assert_eq!(turn(repaired, PAUSE * 10), Some(1));
        // This one cannot be updated, but goes on. That is no reason for the third to wait.
        let at = PAUSE * 10 + UNDER_WAY;
        assert_eq!((turn(repaired, at - 1), turn(repaired, at)), (None, Some(3)));
        let done = [(true, OLD), (true, VERSION), (true, VERSION)];
        assert_eq!((turn(done, at + 60), turn(done, PAUSE * 11)), (None, Some(1)));
        // Servers that go offline later have nothing to do with it.
        assert_eq!(turn([(true, VERSION), (false, VERSION), (true, OLD)], PAUSE * 12), Some(3));
    }
}
