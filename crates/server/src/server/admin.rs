//! Operator console commands.

use std::path::Path;
use std::time::Instant;

use relay_protocol::EventArg;

use super::{PLAYER_JOINED_EVENT, Server, log_script_errors};
use crate::accounts;

const HELP: &str =
    "commands: players | kick <uid> | reset-token <name> | restart <resource> | backup <file>";

impl Server {
    /// Runs one console command line and returns the text to show the operator.
    pub fn admin(&mut self, line: &str, now: Instant) -> String {
        let mut words = line.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (Some("players"), None, _) => self.list_players(),
            (Some("kick"), Some(uid), None) => self.kick(uid, now),
            (Some("reset-token"), Some(name), None) => {
                match accounts::reset_token(self.scripts.database(), name) {
                    Ok(token) => format!("new token for {name}: {token}"),
                    Err(e) => format!("failed: {e}"),
                }
            }
            (Some("restart"), Some(name), None) => self.restart_resource(name),
            (Some("backup"), Some(file), None) => match self.scripts.database().backup(file) {
                Ok(()) => format!("database saved to {file}"),
                Err(e) => format!("backup failed: {e}"),
            },
            _ => HELP.to_string(),
        }
    }

    fn list_players(&self) -> String {
        let mut out = format!("{} logged in", self.world.logged_in().len());
        for (uid, account) in self.world.logged_in() {
            let link = self
                .world
                .peer_of(uid)
                .and_then(|p| self.endpoint.stats(p).map(|s| (p, s)));
            if let Some((peer, s)) = link {
                out += &format!(
                    "\nuid {uid} account {account} {peer} rtt {} ms, {} resent of {}",
                    s.rtt.as_millis(),
                    s.resent,
                    s.reliable_sent
                );
            }
        }
        out
    }

    fn kick(&mut self, uid: &str, now: Instant) -> String {
        let Some(peer) = uid.parse().ok().and_then(|u| self.world.peer_of(u)) else {
            return format!("no player {uid}");
        };
        if let Err(e) = self.endpoint.disconnect(peer, now) {
            return format!("kick failed: {e}");
        }
        // A local disconnect raises no transport event, so clean up here.
        self.drop_player(peer, now);
        format!("kicked uid {uid}")
    }

    fn restart_resource(&mut self, name: &str) -> String {
        if !self.enabled_resources.iter().any(|r| r == name) {
            return format!("{name} is not an enabled resource");
        }
        let dir = Path::new(&self.resources_dir).join(name);
        if let Err(e) = self.scripts.reload_resource(name, &dir) {
            return format!("restart failed, old version still running: {e}");
        }
        // The fresh script must learn who is already connected.
        for (uid, account) in self.world.logged_in() {
            let account_name = accounts::name_of(self.scripts.database(), account);
            let args = [
                EventArg::Int(i64::from(uid)),
                EventArg::Int(account),
                EventArg::Str(account_name.unwrap_or_default()),
            ];
            let r = self.scripts.trigger_in(name, PLAYER_JOINED_EVENT, &args);
            log_script_errors(&r.errors);
        }
        // New logins get the new client script; connected clients keep theirs.
        self.client_scripts =
            super::load_client_scripts(&self.resources_dir, &self.enabled_resources);
        format!("{name} restarted")
    }
}
