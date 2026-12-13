//! A gnomon function replaced by hand, in a test's own database, with a copy
//! whose result no longer matches this build, as an operator might replace
//! it. The function the migrations built is kept under another name, and the
//! copy selects from it.

use super::TestDb;

/// Replaces `function`, whose argument types are `arguments`, with a copy
/// that returns the columns `declared` lists and selects `select` from the
/// function as the migrations built it.
pub async fn replace_function(
    db: &TestDb,
    function: &str,
    arguments: &str,
    declared: &str,
    select: &str,
) {
    let count = arguments.split(',').count();
    let passed: Vec<String> = (1..=count).map(|i| format!("${i}")).collect();
    db.operator()
        .await
        .batch_execute(&format!(
            "alter function gnomon.{function}({arguments}) rename to {function}_as_built;
             create function gnomon.{function}({arguments})
               returns table ({declared})
               language sql stable security invoker
               set search_path = pg_catalog, pg_temp
               as $$ select {select} from gnomon.{function}_as_built({passed}) $$;
             grant execute on function gnomon.{function}({arguments})
               to authenticated, gnomon_worker;",
            passed = passed.join(", "),
        ))
        .await
        .unwrap();
}

/// Replaces `function` with a copy whose column `column` is `expression`, of
/// type `ty`, and whose other columns are as the migrations built them. The
/// expression may name any column of the function's result.
pub async fn replace_column(
    db: &TestDb,
    function: &str,
    arguments: &str,
    column: &str,
    ty: &str,
    expression: &str,
) {
    // The result as the catalog declares it: `TABLE(name type, ...)`. No
    // gnomon column type holds a comma.
    let result: String = db
        .operator()
        .await
        .query_one(
            &format!(
                "select pg_catalog.pg_get_function_result(\
                 'gnomon.{function}({arguments})'::regprocedure)"
            ),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let columns = result
        .strip_prefix("TABLE(")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or_else(|| panic!("{function} returns {result}, not a table"));
    let mut declared = Vec::new();
    let mut select = Vec::new();
    let mut found = false;
    for declaration in columns.split(", ") {
        let (name, _) = declaration.split_once(' ').unwrap();
        if name == column {
            found = true;
            declared.push(format!("{name} {ty}"));
            select.push(expression.to_owned());
        } else {
            declared.push(declaration.to_owned());
            select.push(name.to_owned());
        }
    }
    assert!(found, "{function} returns no column {column}: {result}");
    replace_function(
        db,
        function,
        arguments,
        &declared.join(", "),
        &select.join(", "),
    )
    .await;
}
