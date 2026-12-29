use super::*;

thread_local! {
    static QUERIES: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct Sqlite(pub(crate) rusqlite::Connection);

fn db_error(e: rusqlite::Error) -> DbErr {
    DbErr { message: e.to_string(), no_rows: false }
}

fn bind(p: &Param) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match p {
        Param::Null => Sql::Null,
        Param::Int(n) => Sql::Integer(*n),
        Param::Text(t) => Sql::Text(t.clone()),
    }
}

impl Backend for Sqlite {
    fn dialect(&self) -> Dialect { Dialect::Sqlite }
    fn execute(&self, sql: &str, p: &[Param]) -> Result<usize, DbErr> {
        self.0.execute(sql, rusqlite::params_from_iter(p.iter().map(bind))).map_err(db_error)
    }
    fn execute_batch(&self, sql: &str) -> Result<(), DbErr> {
        self.0.execute_batch(sql).map_err(db_error)
    }
    fn query(&self, sql: &str, p: &[Param]) -> Result<Vec<Row>, DbErr> {
        QUERIES.with(|log| {
            if let Some(log) = log.borrow_mut().as_mut() { log.push(sql.to_owned()); }
        });
        use rusqlite::types::ValueRef;
        let mut s = self.0.prepare(sql).map_err(db_error)?;
        let cols = s.column_count();
        let rows = s.query_map(rusqlite::params_from_iter(p.iter().map(bind)), |r| {
            let mut cells = vec![];
            for i in 0..cols {
                cells.push(match r.get_ref(i)? {
                    ValueRef::Integer(n) => Cell::Int(n),
                    ValueRef::Real(n) => Cell::Real(n),
                    ValueRef::Text(b) => Cell::Text(String::from_utf8_lossy(b).into_owned()),
                    _ => Cell::Null,
                });
            }
            Ok(Row(cells))
        }).map_err(db_error)?;
        rows.map(|r| r.map_err(db_error)).collect()
    }
    fn transactional(&self) -> bool { true }
    fn background(&self) -> bool { true }
    fn begin_read(&self) -> Result<(), DbErr> { self.execute_batch("BEGIN") }
    fn begin(&self) -> Result<(), DbErr> { self.execute_batch("BEGIN IMMEDIATE") }
    fn commit(&self) -> Result<(), DbErr> { self.execute_batch("COMMIT") }
    fn rollback(&self) -> Result<(), DbErr> { self.execute_batch("ROLLBACK") }
}

#[test]
fn quiet_pages_skip_the_full_count() {
    let contract = crate::changes::parse_and_check(r#"
roles:
  own: {title: Own}
entities:
  Deal:
    fields:
      owner: {type: text}
    access:
      - {roles: [own], allow: [read], where: "owner == user.name"}
"#).unwrap();
    let db = Db::new(Box::new(Sqlite(rusqlite::Connection::open_in_memory().unwrap())));
    crate::ensure_tables(&db, &contract).unwrap();
    db.execute_batch(r#"WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2001)
        INSERT INTO "Deal" (id,version,created_at,updated_at,data)
        SELECT 'd'||n,1,'x','x','{"owner":"dev"}' FROM ids"#).unwrap();
    let own = crate::auth::Actor {
        roles: vec!["own".into()], all_data: false, scope: crate::auth::Scope::Use,
        ..crate::auth::dev_actor()
    };
    for (offset, recount) in [(2000, false), (2001, true)] {
        QUERIES.with(|log| *log.borrow_mut() = Some(vec![]));
        let query = format!("limit=50&offset={offset}&quick_total=1");
        let page = crate::listing::list(&db, &contract, &own, "Deal", &contract["entities"]["Deal"], &query).unwrap();
        let queries = QUERIES.with(|log| log.take().unwrap());
        assert_eq!(page["total"], 2001);
        assert_eq!(page["items"].as_array().unwrap().len(), 2001 - offset);
        assert_eq!(queries.iter().any(|sql| sql.contains("COUNT(*)")), recount, "{queries:?}");
        assert_eq!(queries.iter().any(|sql| sql.contains("rowid > ")), recount, "every record is checked only for the count: {queries:?}");
    }
    for actor in [crate::auth::dev_actor(), own] {
        QUERIES.with(|log| *log.borrow_mut() = Some(vec![]));
        let page = crate::listing::list(&db, &contract, &actor, "Deal", &contract["entities"]["Deal"], "limit=50&quick_total=1").unwrap();
        let queries = QUERIES.with(|log| log.take().unwrap());
        assert_eq!(page["next_offset"], 50);
        assert!(queries.iter().any(|sql| sql.starts_with("SELECT id, version") && sql.contains("LIMIT")), "{queries:?}");
        assert!(page.get("total").is_none());
        assert!(queries.iter().all(|sql| !sql.contains("COUNT(*)") || sql.contains("LIMIT 2001")), "{queries:?}");
        assert_eq!(queries.iter().any(|sql| sql.contains("LIMIT 2001")), actor.all_data);
        assert!(queries.iter().all(|sql| !sql.starts_with("SELECT id, version") || sql.contains("LIMIT") && !sql.contains("rowid > ")), "{queries:?}");
    }
}
