use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::{
    graph::GraphClient,
    models::{CoreEvent, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::{
    classify_sync_error, emit_recovered_if_needed, run_storage, CapabilityCircuitBreakers,
    ErrorBackoffState, SyncErrorKind, SyncSharedState, AUTH_EXPIRY_PAUSE_SECS,
};

pub(crate) async fn poll_contacts_quiet(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    token_fp: &str,
) {
    poll_contacts_with_flag(
        graph,
        storage,
        event_tx,
        shared,
        err_backoff,
        &mut breakers.contacts_disabled,
        token_fp,
    )
    .await;
}

pub(crate) async fn poll_contacts_with_flag(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    contacts_disabled: &mut Option<String>,
    token_fp: &str,
) {
    if contacts_disabled.as_deref() == Some(token_fp) {
        return;
    }

    match graph.list_contacts_complete(100).await {
        Ok((contacts, reached_end)) => {
            let to_store = contacts.clone();
            if run_storage(storage, move |st| {
                if reached_end {
                    st.replace_personal_contacts(&to_store)
                } else {
                    st.upsert_contacts(&to_store)
                }
            })
            .await
            .is_ok()
            {
                let _ = event_tx.send(CoreEvent::ContactsUpdated(contacts));
            }
            emit_recovered_if_needed(err_backoff, event_tx);
        }
        Err(err) => match classify_sync_error(&err) {
            SyncErrorKind::Forbidden403 => {
                *contacts_disabled = Some(token_fp.to_string());
            }
            SyncErrorKind::Unauthorized401 => {
                shared.pause_auth(Instant::now(), Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
            }
            SyncErrorKind::Transient => {
                if err_backoff.record_transient_failure(Instant::now()) {
                    let _ = event_tx.send(CoreEvent::SyncStateChanged {
                        busy: false,
                        summary: POLL_RETRY_SUMMARY.to_string(),
                    });
                }
            }
        },
    }
}
