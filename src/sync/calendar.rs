use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::{
    graph::GraphClient,
    models::{CoreEvent, SyncCursor, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::{
    classify_sync_error, emit_recovered_if_needed, is_expired_delta_error, run_storage,
    CapabilityCircuitBreakers, ErrorBackoffState, SyncErrorKind, SyncSharedState,
    AUTH_EXPIRY_PAUSE_SECS,
};

pub(crate) fn default_calendar_window() -> (String, String) {
    let now = chrono::Utc::now();
    let start = (now - chrono::Duration::days(7)).to_rfc3339();
    let end = (now + chrono::Duration::days(30)).to_rfc3339();
    (start, end)
}

/// Lower bound for calendar views read from the cache: the same "now - 7 days" the sync engine fetches from.
pub(crate) fn calendar_cache_window_start() -> String {
    default_calendar_window().0
}

pub(crate) async fn poll_calendar_quiet(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    breakers: &mut CapabilityCircuitBreakers,
    token_fp: &str,
) {
    poll_calendar_with_flag(
        graph,
        storage,
        event_tx,
        shared,
        err_backoff,
        &mut breakers.calendar_disabled,
        token_fp,
    )
    .await;
}

pub(crate) async fn poll_calendar_with_flag(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    shared: &SyncSharedState,
    err_backoff: &mut ErrorBackoffState,
    calendar_disabled: &mut Option<String>,
    token_fp: &str,
) {
    if calendar_disabled.as_deref() == Some(token_fp) {
        return;
    }

    let (start_iso, end_iso) = default_calendar_window();
    let cursor = run_storage(storage, |st| st.get_sync_cursor("calendar_delta"))
        .await
        .ok()
        .flatten();
    let today_utc = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let stale_day_cursor = cursor.as_ref().is_some_and(|c| {
        c.last_synced_at
            .trim()
            .get(..10)
            .is_some_and(|day| day != today_utc.as_str())
    });
    let effective_cursor_link = if stale_day_cursor {
        None
    } else {
        cursor
            .as_ref()
            .and_then(|c| c.delta_link.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let had_delta_link = effective_cursor_link.is_some();

    let delta_res = graph
        .delta_calendar_view(&start_iso, &end_iso, effective_cursor_link)
        .await;

    let res = match delta_res {
        Ok((events, removed_ids, new_delta_link)) => {
            let delta_complete = new_delta_link
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some();
            let reconcile_window = !had_delta_link && delta_complete;
            let effective_delta =
                new_delta_link.or_else(|| cursor.as_ref().and_then(|c| c.delta_link.clone()));
            let sync_cursor = SyncCursor {
                scope_key: "calendar_delta".to_string(),
                delta_link: effective_delta,
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            };
            let s_iso = start_iso.clone();
            let e_iso = end_iso.clone();
            let stored = run_storage(storage, move |st| {
                let has_changes = st.apply_calendar_delta(
                    &s_iso,
                    &e_iso,
                    &events,
                    &removed_ids,
                    reconcile_window,
                    &sync_cursor,
                )?;
                if has_changes {
                    let list = st.list_calendar_events(Some(&s_iso), None, 200)?;
                    Ok(Some(list))
                } else {
                    Ok(None)
                }
            })
            .await;
            match stored {
                Ok(Some(list)) => {
                    let _ = event_tx.send(CoreEvent::CalendarEventsUpdated(list));
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(err) => Err(err),
            }
        }
        Err(err) if is_expired_delta_error(&err) => {
            match graph
                .list_calendar_view_complete(&start_iso, &end_iso, 100)
                .await
            {
                Ok((events, reached_end)) => {
                    let to_store = events.clone();
                    let s_iso = start_iso.clone();
                    let e_iso = end_iso.clone();
                    let list = run_storage(storage, move |st| {
                        st.upsert_sync_cursor(&SyncCursor {
                            scope_key: "calendar_delta".to_string(),
                            delta_link: None,
                            history_next_link: None,
                            last_synced_at: chrono::Utc::now().to_rfc3339(),
                        })?;
                        if reached_end {
                            st.replace_calendar_events_in_window(&s_iso, &e_iso, &to_store)?;
                        } else {
                            st.upsert_calendar_events(&to_store)?;
                        }
                        st.list_calendar_events(Some(&s_iso), None, 200)
                    })
                    .await
                    .unwrap_or(events);
                    let _ = event_tx.send(CoreEvent::CalendarEventsUpdated(list));
                    Ok(())
                }
                Err(fallback_err) => Err(fallback_err),
            }
        }
        Err(err) => Err(err),
    };

    if let Err(err) = res {
        match classify_sync_error(&err) {
            SyncErrorKind::Forbidden403 => {
                *calendar_disabled = Some(token_fp.to_string());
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
        }
    } else {
        emit_recovered_if_needed(err_backoff, event_tx);
    }
}
