//! The hub's own contract answers.

use contract::server::AdminSource;
use contract::{CONTRACT_VERSION, Capability, Check, Manifest, State, Status};

use crate::build_info::{BUILT_AT, COMMIT, VERSION};
use crate::db::Db;

pub struct HubAdmin {
    pub db: Db,
}

impl AdminSource for HubAdmin {
    fn manifest(&self) -> Manifest {
        Manifest {
            contract: CONTRACT_VERSION.to_string(),
            service: "ninja-admin-hub".to_string(),
            version: VERSION.to_string(),
            commit: COMMIT.to_string(),
            built_at: BUILT_AT.to_string(),
            capabilities: vec![Capability::Status],
            metrics: vec![],
            actions: vec![],
        }
    }

    fn status(&self) -> Status {
        let (state, detail) = match self.db.ping() {
            Ok(()) => (State::Ok, String::new()),
            Err(_) => (State::Down, "the database did not answer".to_string()),
        };
        Status {
            state,
            version: VERSION.to_string(),
            started_at: self.db.started_at().to_string(),
            checks: vec![Check {
                id: "database".to_string(),
                state,
                detail,
            }],
        }
    }
}
