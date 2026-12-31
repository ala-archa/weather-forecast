//! Versions of the databases.
//!
//! A database of a later version stays usable for the previous program, so that a new one
//! can be taken back without losing the queue and the numbers of the releases. That holds
//! because a step only adds tables and indexes: the previous program does not know them.
//! Rows are written by position, that is why a step never adds a column. A new table must
//! not hold rows of the old ones by a reference either, the previous program removes them.
//! Any other change takes the number `COMPATIBLE`.

use rusqlite::{Connection, Transaction};

/// The first version that programs of these versions refuse.
pub(super) const COMPATIBLE: i64 = 100;

pub(super) fn version(database: &Connection) -> rusqlite::Result<i64> {
    database.pragma_query_value(None, "user_version", |row| row.get(0))
}

pub(super) fn is_known(version: i64) -> bool {
    (0..COMPATIBLE).contains(&version)
}

/// Makes the steps that the database has not seen yet, the version is the number of the
/// steps made. A later one stays as it is. A version that is not known is returned, and the
/// database must be left alone.
pub(super) fn update(
    transaction: &Transaction<'_>,
    steps: &[&str],
) -> rusqlite::Result<Option<i64>> {
    let found = version(transaction)?;
    if !is_known(found) {
        return Ok(Some(found));
    }
    for (step, number) in steps.iter().zip(1..).filter(|(_, number)| *number > found) {
        transaction.execute_batch(step)?;
        transaction.pragma_update(None, "user_version", number)?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_program_goes_on_with_a_later_database() {
        let mut database = Connection::open_in_memory().unwrap();
        let mut update = |steps: &[&str]| {
            let transaction = database.transaction().unwrap();
            let refused = super::update(&transaction, steps).unwrap();
            transaction.commit().unwrap();
            (refused, version(&database).unwrap())
        };
        let first = "CREATE TABLE a (x INTEGER) STRICT; INSERT INTO a VALUES (1);";
        let second = "CREATE TABLE b (x INTEGER) STRICT; INSERT INTO b SELECT x FROM a;";
        assert_eq!(update(&[first]), (None, 1));
        assert_eq!(update(&[first, second]), (None, 2));
        // Taken back and installed again.
        assert_eq!(update(&[first]), (None, 2));
        assert_eq!(update(&[first, second]), (None, 2));
        let sum = "SELECT (SELECT sum(x) FROM a) + (SELECT sum(x) FROM b)";
        let sum: i64 = database.query_row(sum, [], |row| row.get(0)).unwrap();
        assert_eq!(sum, 2);
        let last = COMPATIBLE - 1;
        database.pragma_update(None, "user_version", last).unwrap();
        let transaction = database.transaction().unwrap();
        assert_eq!(super::update(&transaction, &[first]).unwrap(), None);
        assert_eq!(version(&transaction).unwrap(), last);
        transaction.commit().unwrap();
        for other in [-1, COMPATIBLE] {
            database.pragma_update(None, "user_version", other).unwrap();
            let transaction = database.transaction().unwrap();
            assert_eq!(super::update(&transaction, &[first]).unwrap(), Some(other));
        }
    }
}
