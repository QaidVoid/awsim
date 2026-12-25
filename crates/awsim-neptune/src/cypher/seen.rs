use std::collections::HashMap;

use super::eval::Run;
use super::value::{MAX_KEY_LENGTH, Value};
use crate::errors::{QueryError, QueryResult};

/// The different rows that a clause has met, in the order of their first use.
#[derive(Default)]
pub struct Seen {
    positions: HashMap<Vec<u8>, usize>,
}

impl Seen {
    /// Adds a row. Answers whether it is new.
    pub fn insert(&mut self, run: &Run, row: &[Value]) -> QueryResult<bool> {
        let known = self.positions.len();
        Ok(self.position(run, row)? == known)
    }

    /// The position of a row among the different rows. A new row comes last.
    pub fn position(&mut self, run: &Run, row: &[Value]) -> QueryResult<usize> {
        let mut key = Vec::new();
        row.iter().for_each(|value| value.write_key(&mut key));
        if key.len() > MAX_KEY_LENGTH {
            return Err(QueryError::out_of_memory());
        }
        if let Some(position) = self.positions.get(&key) {
            return Ok(*position);
        }
        run.keep_key(&key)?;
        let position = self.positions.len();
        self.positions.insert(key, position);
        Ok(position)
    }
}
