use std::ops::Deref;

use pgdog_config::QueryParserLevel;

use super::prelude::*;
use crate::net::{DataRow, Message};

fn load_test_at(level: QueryParserLevel) {
    crate::config::load_test();
    let mut config = crate::config::config().deref().clone();
    config.config.general.query_parser = level;
    crate::config::set(config).unwrap();
    crate::backend::databases::reload_from_existing().unwrap();
}

async fn simple(client: &mut TestClient, query: &str) -> Vec<Message> {
    client.send_simple(Query::new(query)).await;
    client.read_until('Z').await.expect(query)
}

fn first_text(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .find(|m| m.code() == 'D')
        .and_then(|m| DataRow::try_from(m.clone()).ok())
        .and_then(|row| row.get_text(0))
}

// Que's poller creates these at start-up and calls them on every poll.
const QUE_POLLER_SETUP: &str = "-- Temporary composite type\n\
    CREATE TYPE pg_temp.pgdog_test_result AS (locked boolean);\n\
    CREATE FUNCTION pg_temp.pgdog_test_fn() RETURNS int AS $$ SELECT 42 $$ LANGUAGE sql;";

#[tokio::test]
async fn test_pg_temp_objects_pin_until_discard_temp() {
    for level in [
        QueryParserLevel::Auto,
        QueryParserLevel::SessionControlAndLocks,
    ] {
        load_test_at(level);
        let mut client = TestClient::new(Parameters::default()).await;

        simple(&mut client, QUE_POLLER_SETUP).await;
        assert!(client.backend_locked(), "{level:?}");

        let rows = simple(&mut client, "SELECT pg_temp.pgdog_test_fn()").await;
        assert_eq!(first_text(&rows).as_deref(), Some("42"));
        assert!(client.backend_locked());

        simple(&mut client, "DISCARD TEMP").await;
        assert!(!client.backend_locked(), "{level:?}");
    }
}

#[tokio::test]
async fn test_temp_view_pins() {
    load_test_at(QueryParserLevel::Auto);
    let mut client = TestClient::new(Parameters::default()).await;

    simple(
        &mut client,
        "CREATE TEMP VIEW pgdog_test_view AS SELECT 1 AS x",
    )
    .await;
    assert!(client.backend_locked());
}

#[tokio::test]
async fn test_pg_temp_objects_created_in_rolled_back_transaction_unpin() {
    load_test_at(QueryParserLevel::Auto);
    let mut client = TestClient::new(Parameters::default()).await;

    simple(&mut client, "BEGIN").await;
    simple(&mut client, QUE_POLLER_SETUP).await;
    simple(&mut client, "ROLLBACK").await;
    assert!(!client.backend_locked());
}

#[tokio::test]
async fn test_session_set_config_with_parameter_does_not_leak() {
    load_test_at(QueryParserLevel::Auto);
    let mut client = TestClient::new(Parameters::default()).await;

    client
        .send(Parse::new_anonymous(
            "SELECT set_config('pgdog_test.leak', $1, false)",
        ))
        .await;
    client
        .send(Bind::new_params("", &[Parameter::new(b"leaked")]))
        .await;
    client.send(Execute::new()).await;
    client.send(Sync).await;
    client.try_process().await.expect("set_config");
    client.read_until('Z').await.expect("set_config result");
    assert!(!client.backend_locked());

    // The only server connection goes back to the pool and is reused here.
    let rows = simple(
        &mut client,
        "SELECT coalesce(current_setting('pgdog_test.leak', true), '')",
    )
    .await;
    assert_ne!(first_text(&rows).as_deref(), Some("leaked"));
}

fn load_single_connection_test_pool() {
    load_test_at(QueryParserLevel::Auto);
    let mut config = crate::config::config().deref().clone();
    config.config.general.default_pool_size = 1;
    config.config.general.min_pool_size = 0;
    crate::config::set(config).unwrap();
    crate::backend::databases::reload_from_existing().unwrap();
}

// pg_dump and psql start with set_config('search_path', '', false). A later
// client that never set the parameter must not inherit it on the shared server
// connection. Postgres 18 reports search_path changes (ParameterStatus), which
// PgDog picks up on its own; statement_timeout, like search_path before 18, isn't
// reported, so only the parser can track it.
#[tokio::test]
async fn test_session_settings_do_not_leak_to_next_client() {
    for (param, value, shown) in [
        ("search_path", "''", "\"\""),
        ("statement_timeout", "'4321'", "4321ms"),
    ] {
        for query in [
            format!("SELECT pg_catalog.set_config('{param}', {value}, false)"),
            format!("SET {param} TO {value}"),
        ] {
            load_single_connection_test_pool();
            let mut tool = TestClient::new(Parameters::default()).await.leak_pool();
            let mut app = TestClient::new(Parameters::default()).await.leak_pool();

            let show = format!("SHOW {param}");
            let default = first_text(&simple(&mut app, &show).await);
            simple(&mut tool, &query).await;
            assert_eq!(
                first_text(&simple(&mut tool, &show).await).as_deref(),
                Some(shown),
                "{query}"
            );

            assert_eq!(
                first_text(&simple(&mut app, &show).await),
                default,
                "{query}"
            );
        }
    }
}

// pg_dump uses SQL-level PREPARE. Below prepared_statements = "full" PgDog
// doesn't rename it, so it lives on the server connection and must be gone
// before the next client gets that connection.
#[tokio::test]
async fn test_sql_prepare_does_not_leak() {
    load_single_connection_test_pool();
    let mut tool = TestClient::new(Parameters::default()).await.leak_pool();
    let mut app = TestClient::new(Parameters::default()).await.leak_pool();

    simple(&mut tool, "PREPARE pgdog_test_stmt AS SELECT 1").await;
    assert!(!tool.backend_locked());

    let rows = simple(&mut app, "PREPARE pgdog_test_stmt AS SELECT 2").await;
    assert!(
        rows.iter().all(|m| m.code() != 'E'),
        "prepared statement leaked to the next client"
    );
}
