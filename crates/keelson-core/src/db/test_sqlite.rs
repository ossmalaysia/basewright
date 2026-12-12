use super::*;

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
    fn begin_read(&self) -> Result<(), DbErr> { self.execute_batch("BEGIN") }
    fn begin(&self) -> Result<(), DbErr> { self.execute_batch("BEGIN IMMEDIATE") }
    fn commit(&self) -> Result<(), DbErr> { self.execute_batch("COMMIT") }
    fn rollback(&self) -> Result<(), DbErr> { self.execute_batch("ROLLBACK") }
}
