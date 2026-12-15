//! Session state that PgDog doesn't otherwise track.

use pg_raw_parse::walk::{self, Recurse};
use pg_raw_parse::{Node, nodes};

#[cfg(test)]
mod test;

/// What a request does to the server session beyond the statement itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionState {
    /// Creates temporary objects (views, functions, types, ...)
    /// that only exist on this server connection.
    pub(crate) temp_objects: bool,
    /// Changes session settings we can't replay, e.g. `set_config(name, $1, false)`.
    pub(crate) untracked_settings: bool,
    /// SQL-level `PREPARE`, which lives on the server connection
    /// unless PgDog rewrites it (prepared_statements = "full").
    pub(crate) sql_prepare: bool,
}

impl SessionState {
    pub(crate) fn from_stmts<'a>(stmts: impl IntoIterator<Item = Node<'a>>) -> Self {
        let mut state = Self::default();
        for (index, stmt) in stmts.into_iter().enumerate() {
            // Only the first statement's temp table is tracked by name.
            state.temp_objects |=
                creates_temp_object(stmt) || (index > 0 && creates_temp_table(stmt));
            state.untracked_settings |= calls_session_set_config(stmt);
            state.sql_prepare |= matches!(stmt, Node::PrepareStmt(_));
        }
        state
    }
}

/// `CREATE TEMP VIEW`, `CREATE TEMP TABLE AS`, and functions, types,
/// domains or relations created in the `pg_temp` schema.
/// Plain `CREATE TEMP TABLE` / `SEQUENCE` are tracked by name elsewhere.
fn creates_temp_object(stmt: Node<'_>) -> bool {
    let temp_rel = |rv: Option<&nodes::RangeVar>| {
        rv.is_some_and(|rv| {
            rv.relpersistence == b't' as std::ffi::c_char || rv.schemaname() == Some("pg_temp")
        })
    };
    let temp_name = |first: Option<&str>| first == Some("pg_temp");

    match stmt {
        Node::ViewStmt(s) => temp_rel(s.view()),
        Node::CreateTableAsStmt(s) => temp_rel(s.into().and_then(|i| i.rel())),
        Node::CompositeTypeStmt(s) => temp_rel(s.typevar()),
        Node::CreateStmt(s) => s
            .relation()
            .is_some_and(|rv| rv.schemaname() == Some("pg_temp")),
        Node::CreateFunctionStmt(s) => temp_name(s.funcname().into_iter().find_map(Node::as_str)),
        Node::DefineStmt(s) => temp_name(s.defnames().iter().find_map(|n| n.sval())),
        Node::CreateEnumStmt(s) => temp_name(s.type_name().iter().find_map(|n| n.sval())),
        Node::CreateRangeStmt(s) => temp_name(s.type_name().iter().find_map(|n| n.sval())),
        Node::CreateDomainStmt(s) => temp_name(s.domainname().iter().find_map(|n| n.sval())),
        Node::SelectStmt(s) => s.into_clause().is_some_and(|into| temp_rel(into.rel())),
        _ => false,
    }
}

fn creates_temp_table(stmt: Node<'_>) -> bool {
    let temp = |rv: Option<&nodes::RangeVar>| {
        rv.is_some_and(|rv| rv.relpersistence == b't' as std::ffi::c_char)
    };
    match stmt {
        Node::CreateStmt(s) => temp(s.relation()),
        Node::CreateSeqStmt(s) => temp(s.sequence()),
        _ => false,
    }
}

/// `set_config(name, value, is_local)` anywhere in the statement, unless
/// `is_local` is the literal `true`.
fn calls_session_set_config(stmt: Node<'_>) -> bool {
    // The walker only understands queries and expressions.
    if !matches!(
        stmt,
        Node::SelectStmt(_) | Node::InsertStmt(_) | Node::UpdateStmt(_) | Node::DeleteStmt(_)
    ) {
        return false;
    }
    walk::walk_manual(stmt, |node| match node {
        Node::FuncCall(func) if is_set_config(func) && !is_local(func) => {
            std::ops::ControlFlow::Break(())
        }
        _ => Recurse::yes(),
    })
    .is_some()
}

fn is_set_config(func: &nodes::FuncCall) -> bool {
    let mut parts = func.funcname().into_iter().filter_map(Node::as_str);
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some("set_config"), None, None) | (Some("pg_catalog"), Some("set_config"), None)
    )
}

fn is_local(func: &nodes::FuncCall) -> bool {
    match func.args().get(2) {
        Some(Node::A_Const(c)) => c.val().and_then(|v| v.bool_value()) == Some(true),
        Some(Node::TypeCast(c)) => {
            matches!(c.arg(), Node::A_Const(a) if a.val().and_then(|v| v.bool_value()) == Some(true))
        }
        _ => false,
    }
}
