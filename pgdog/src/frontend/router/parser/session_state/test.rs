use super::*;

fn state(query: &str) -> SessionState {
    let ast = pg_raw_parse::parse(query).expect("valid SQL");
    SessionState::from_stmts(ast.stmts())
}

#[test]
fn test_temp_objects() {
    for query in [
        "CREATE TEMP VIEW v AS SELECT 1",
        "CREATE OR REPLACE TEMPORARY VIEW v AS SELECT 1",
        "CREATE TEMP TABLE t AS SELECT 1",
        "SELECT 1 INTO TEMP t",
        "CREATE TYPE pg_temp.r AS (locked boolean)",
        "CREATE TYPE pg_temp.e AS ENUM ('a')",
        "CREATE DOMAIN pg_temp.d AS int",
        "CREATE FUNCTION pg_temp.f() RETURNS int AS 'SELECT 1' LANGUAGE sql",
        "CREATE TABLE pg_temp.t (x int)",
        "SELECT 1; CREATE TEMP TABLE t (x int)",
        // Que's poller setup.
        "CREATE TYPE pg_temp.que_query_result AS (locked boolean, remaining_priorities jsonb); \
         CREATE FUNCTION pg_temp.que_highest_remaining_priority(priorities jsonb) RETURNS smallint \
         AS $$ SELECT 1::smallint $$ STABLE LANGUAGE SQL",
    ] {
        assert!(state(query).temp_objects, "{query}");
    }
}

#[test]
fn test_not_temp_objects() {
    for query in [
        "CREATE TEMP TABLE t (x int)",
        "CREATE TEMP SEQUENCE s",
        "CREATE VIEW v AS SELECT 1",
        "CREATE TYPE public.r AS (x int)",
        "CREATE FUNCTION f() RETURNS int AS 'SELECT 1' LANGUAGE sql",
        "SELECT pg_temp.f()",
        "SELECT 1 INTO t",
    ] {
        assert!(!state(query).temp_objects, "{query}");
    }
}

#[test]
fn test_sql_prepare() {
    assert!(state("PREPARE p(oid) AS SELECT $1").sql_prepare);
    assert!(!state("PREPARE TRANSACTION 'x'").sql_prepare);
    assert!(!state("EXECUTE p(1)").sql_prepare);
}

#[test]
fn test_session_set_config() {
    for query in [
        "SELECT set_config('application_name', $1, false)",
        "SELECT pg_catalog.set_config('a.b', 'c', false)",
        "SELECT set_config('a.b', 'c', $1)",
        "SELECT 1, (SELECT set_config('a.b', 'c', false))",
    ] {
        assert!(state(query).untracked_settings, "{query}");
    }
    for query in [
        "SELECT set_config('a.b', 'c', true)",
        "SELECT set_config('a.b', 'c', true::boolean)",
        "SELECT current_setting('a.b')",
    ] {
        assert!(!state(query).untracked_settings, "{query}");
    }
}
