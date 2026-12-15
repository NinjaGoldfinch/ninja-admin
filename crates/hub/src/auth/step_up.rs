//! Step-up: a passkey check from a signed-in session that sets `step_up_at_ms`
//! on that session only. It runs the same assertion as sign-in (the code is
//! `Auth::verify_assertion`), makes no session and sets no cookie.
//!
//! Any registered passkey may do it: there is one owner, and each passkey was
//! added with the setup code or a fresh step-up.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::json;

use super::{Auth, Kind, Res, Session, Stop, blocking, ct_eq, json_ok, read_body};
use crate::audit::{Note, Summary, noted};
use crate::db::Db;

pub(super) async fn start(State(auth): State<Arc<Auth>>, req: Request) -> Response {
    let result = auth.do_step_up_start(req).await;
    auth.settle(result)
}

pub(super) async fn finish(State(auth): State<Arc<Auth>>, req: Request) -> Response {
    let result = auth.do_step_up_finish(req).await;
    auth.settle(result)
}

impl Auth {
    async fn do_step_up_start(self: &Arc<Self>, req: Request) -> Res {
        let session = req
            .extensions()
            .get::<Session>()
            .cloned()
            .ok_or(Stop::NoSession)?;
        read_body(req).await?;
        let challenge = self.new_challenge(Kind::StepUp(session.hash))?;
        Ok(self.options(&challenge))
    }

    async fn do_step_up_finish(self: &Arc<Self>, req: Request) -> Res {
        let now = self.now_ms();
        self.check_lock(now)?;
        let session = req
            .extensions()
            .get::<Session>()
            .cloned()
            .ok_or(Stop::NoSession)?;
        let (_headers, bytes) = read_body(req).await?;
        let hash = session.hash;
        // The challenge must have been started by this very session.
        let (key, count) = self
            .verify_assertion(&bytes, now, |kind| match kind {
                Kind::StepUp(started_by) if ct_eq(started_by, &hash) => Ok(()),
                _ => Err(Stop::Fail("challenge kind")),
            })
            .await?;
        let (me, at, passkey) = (self.clone(), self.now(), key.id);
        let stepped = blocking(move || me.db.step_up(passkey, i64::from(count), &hash, at))
            .await
            .and_then(Result::ok)
            .ok_or(Stop::Unavailable)?;
        if !stepped {
            // The session ended meanwhile.
            return Err(Stop::NoSession);
        }
        tracing::info!("step-up passed");
        Ok(noted(
            json_ok(json!({"ok": true})),
            Note::allowed(None, Summary::new().int("passkey", key.id)),
        ))
    }
}

impl Db {
    /// Stores the passkey's counter and last-used time and sets the session's
    /// `step_up_at_ms` to `now_ms`, in one transaction. It returns `false`, with
    /// nothing changed, when the session is gone. `created_at_ms` is not touched,
    /// so the absolute cap does not move.
    pub fn step_up(
        &self,
        passkey_id: i64,
        sign_count: i64,
        id_hash: &[u8],
        now_ms: i64,
    ) -> Result<bool, String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE passkeys SET sign_count = ?2, last_used_at_ms = ?3 WHERE id = ?1",
            (passkey_id, sign_count, now_ms),
        )
        .map_err(|e| e.to_string())?;
        let n = tx
            .execute(
                "UPDATE sessions SET step_up_at_ms = ?2 WHERE id_hash = ?1",
                (id_hash, now_ms),
            )
            .map_err(|e| e.to_string())?;
        if n != 1 {
            return Ok(false);
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(true)
    }
}
