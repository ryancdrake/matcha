// Small helpers for reading values out of turso::Row.

use anyhow::{anyhow, Result};

pub fn col_text(row: &turso::Row, idx: usize) -> Result<String> {
    let v = row.get_value(idx).map_err(|e| anyhow!("col {idx}: {e}"))?;
    if v.is_null() {
        return Ok(String::new());
    }
    match v {
        turso::Value::Text(s) => Ok(s),
        _ => Err(anyhow!("col {idx} not text")),
    }
}

pub fn col_opt_text(row: &turso::Row, idx: usize) -> Result<Option<String>> {
    let v = row.get_value(idx).map_err(|e| anyhow!("col {idx}: {e}"))?;
    if v.is_null() {
        return Ok(None);
    }
    match v {
        turso::Value::Text(s) => Ok(Some(s)),
        _ => Err(anyhow!("col {idx} not text")),
    }
}

pub fn col_i64(row: &turso::Row, idx: usize) -> Result<i64> {
    let v = row.get_value(idx).map_err(|e| anyhow!("col {idx}: {e}"))?;
    match v {
        turso::Value::Integer(i) => Ok(i),
        _ => Err(anyhow!("col {idx} not integer")),
    }
}

pub fn col_opt_i64(row: &turso::Row, idx: usize) -> Result<Option<i64>> {
    let v = row.get_value(idx).map_err(|e| anyhow!("col {idx}: {e}"))?;
    if v.is_null() {
        return Ok(None);
    }
    match v {
        turso::Value::Integer(i) => Ok(Some(i)),
        _ => Err(anyhow!("col {idx} not integer")),
    }
}

pub fn col_opt_f64(row: &turso::Row, idx: usize) -> Result<f64> {
    let v = row.get_value(idx).map_err(|e| anyhow!("col {idx}: {e}"))?;
    if v.is_null() {
        return Ok(0.0);
    }
    match v {
        turso::Value::Real(f) => Ok(f),
        turso::Value::Integer(i) => Ok(i as f64),
        _ => Err(anyhow!("col {idx} not real")),
    }
}
