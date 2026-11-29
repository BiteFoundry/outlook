//! Shared MCP handler execution context (blocking storage runner, Graph permission error
//! formatting, and entity resolvers).

use anyhow::Result;

use crate::{cli, graph::GraphClient, resolver, storage::Storage};

use super::args::format_error;

pub(super) async fn with_storage<T, F>(storage: &Storage, f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&Storage) -> Result<T> + Send + 'static,
{
    let storage = storage.clone();
    tokio::task::spawn_blocking(move || f(&storage))
        .await
        .map_err(|err| anyhow::anyhow!("storage task panicked: {err}"))?
}

pub(super) async fn map_graph_err(graph: &GraphClient, err: anyhow::Error) -> String {
    format_error(cli::wrap_graph_permission_error(graph, err).await)
}

pub(super) async fn map_graph_result<T>(graph: &GraphClient, res: Result<T>) -> Result<T, String> {
    match res {
        Ok(val) => Ok(val),
        Err(err) => Err(map_graph_err(graph, err).await),
    }
}

pub(super) async fn resolve_mail_folder_mcp(
    storage: &Storage,
    graph: &GraphClient,
    folder_query: &str,
    offline: bool,
) -> Result<crate::models::MailFolder, String> {
    if offline {
        let q = folder_query.to_string();
        return with_storage(storage, move |s| {
            resolver::resolve_mail_folder_cached(s, &q)
        })
        .await
        .map_err(format_error);
    }
    map_graph_result(
        graph,
        resolver::resolve_mail_folder(graph, storage, folder_query, false).await,
    )
    .await
}

pub(super) async fn resolve_todo_list_mcp(
    storage: &Storage,
    graph: &GraphClient,
    list_query: Option<&str>,
    offline: bool,
) -> Result<crate::models::TodoList, String> {
    let q = list_query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tasks")
        .to_string();
    if offline {
        return with_storage(storage, move |s| resolver::resolve_todo_list_cached(s, &q))
            .await
            .map_err(format_error);
    }
    map_graph_result(
        graph,
        resolver::resolve_todo_list(graph, storage, &q, false).await,
    )
    .await
}
