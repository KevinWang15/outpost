//! Hosted account recovery mail. An HTTP acknowledgement only depends on queue admission.
use crate::auth::{AccountEmail, AccountMailer, Deployment, build_account_email};
use crate::db::{random_token_b64url, sha256_hex};
use crate::error::{ServerError, ServerResult};
use crate::signed::now_ms;
use outpost_protocol::auth::AccountUser;
use rusqlite::{OptionalExtension, params};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const MAX_PENDING: usize = 1024;
const MAX_AGE_MS: i64 = 15 * 60_000;
const LEASE_MS: i64 = 120_000;

pub(crate) async fn issue_link(
    deployment: &Deployment,
    user: &AccountUser,
    purpose: &'static str,
) -> ServerResult<AccountEmail> {
    let hosted = deployment
        .hosted()
        .ok_or_else(|| ServerError::not_found("Not found"))?;
    let token = random_token_b64url();
    let (path, ttl) = match purpose {
        "verify" => ("/verify-email", 24 * 60 * 60_000),
        "reset" => ("/reset-password", 60 * 60_000),
        _ => return Err(ServerError::internal("Unknown account link purpose")),
    };
    let mut url = hosted
        .public_url
        .join(path)
        .map_err(|e| ServerError::internal(e.to_string()))?;
    url.query_pairs_mut().append_pair("token", &token);
    deployment
        .db
        .issue_account_token(
            user.id.clone(),
            purpose,
            sha256_hex(token.as_bytes()),
            now_ms() + ttl,
        )
        .await?;
    Ok(build_account_email(
        &user.name,
        &user.email,
        url.as_str(),
        purpose,
    ))
}

#[derive(Clone)]
pub(crate) struct AccountMailQueue {
    deployment: Arc<Deployment>,
    wake: Arc<Notify>,
}

impl AccountMailQueue {
    pub(crate) fn start(deployment: Arc<Deployment>, shutdown: CancellationToken) -> Self {
        let queue = Self {
            deployment,
            wake: Arc::new(Notify::new()),
        };
        if queue.deployment.hosted().is_some() {
            tokio::spawn(queue.clone().run(shutdown));
        }
        queue
    }

    pub(crate) async fn enqueue(&self, email: String, purpose: &'static str) -> ServerResult<()> {
        let inserted = self
            .deployment
            .db
            .write(move |db| {
                Ok(db.execute(
                    "INSERT INTO account_mail_requests(email, purpose, requested_at)
                 SELECT ?1, ?2, ?3 WHERE (SELECT count(*) FROM account_mail_requests) < ?4",
                    params![email, purpose, now_ms(), MAX_PENDING],
                )?)
            })
            .await?;
        if inserted == 0 {
            return Err(ServerError::service_unavailable(
                "Email requests are busy. Please try again later.",
            ));
        }
        self.wake.notify_one();
        Ok(())
    }

    async fn run(self, shutdown: CancellationToken) {
        while !shutdown.is_cancelled() {
            match self.process_next().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(status = %e.status, "Account mail worker could not process its queue")
                }
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.wake.notified() => {}
                // Also recover a lease left by a stopped process.
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    }

    async fn process_next(&self) -> ServerResult<bool> {
        let now = now_ms();
        let lease = now + LEASE_MS;
        // Claim the FIFO head atomically. Keep the row until delivery finishes and never hold
        // a database connection across a mail provider call.
        let job = self
            .deployment
            .db
            .write(move |db| {
                Ok(db
                    .query_row(
                        "UPDATE account_mail_requests SET lease_until = ?1
                 WHERE id = (SELECT min(id) FROM account_mail_requests) AND lease_until <= ?2
                 RETURNING id, email, purpose = 'verify', requested_at",
                        params![lease, now],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, bool>(2)?,
                                row.get::<_, i64>(3)?,
                            ))
                        },
                    )
                    .optional()?)
            })
            .await?;
        let Some((id, email, verify, requested_at)) = job else {
            return Ok(false);
        };
        if now - requested_at <= MAX_AGE_MS
            && let Some(stored) = self.deployment.db.user_by_email(email).await?
            && (!verify || stored.user.email_verified_at.is_none())
        {
            let purpose = if verify { "verify" } else { "reset" };
            let message = issue_link(&self.deployment, &stored.user, purpose).await?;
            let hosted = self.deployment.hosted().expect("hosted mail worker");
            // Local development without a provider simulates delivery in the server log.
            let mailer = hosted.mailer.as_ref().unwrap_or(&AccountMailer::Log);
            for attempt in 1..=2 {
                if matches!(
                    tokio::time::timeout(Duration::from_secs(25), mailer.send(&message)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
                tracing::warn!(purpose, attempt, "Account email delivery failed");
                if attempt == 1 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
        self.deployment
            .db
            .write(move |db| {
                db.execute(
                    "DELETE FROM account_mail_requests WHERE id = ?1 AND lease_until = ?2",
                    params![id, lease],
                )?;
                Ok(())
            })
            .await?;
        Ok(true)
    }
}
