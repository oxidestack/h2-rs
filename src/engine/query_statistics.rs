//! `org.h2.engine.QueryStatisticsData`: what `SET QUERY_STATISTICS TRUE` collects per statement text and
//! `INFORMATION_SCHEMA.QUERY_STATISTICS` shows.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// `QueryStatisticsData.QueryEntry`: Welford's running mean and variance, as H2 keeps them. The minimums start at 0
/// and stay there (`Math.min(x, 0)` of a field nobody initialises), as in H2.
#[derive(Clone, Debug)]
pub struct QueryEntry {
    pub sql_statement: String,
    pub count: i32,
    /// Milliseconds since 1970 of the last update.
    pub last_update_time: i64,
    pub execution_time_min_nanos: i64,
    pub execution_time_max_nanos: i64,
    pub execution_time_cumulative_nanos: i64,
    pub row_count_min: i64,
    pub row_count_max: i64,
    pub row_count_cumulative: i64,
    pub execution_time_mean_nanos: f64,
    pub row_count_mean: f64,
    execution_time_m2_nanos: f64,
    row_count_m2: f64,
    /// Arrival order, for the stable sort of equal update times.
    seq: u64,
}

impl QueryEntry {
    fn new(sql: &str, seq: u64) -> Self {
        QueryEntry {
            sql_statement: sql.to_string(),
            count: 0,
            last_update_time: 0,
            execution_time_min_nanos: 0,
            execution_time_max_nanos: 0,
            execution_time_cumulative_nanos: 0,
            row_count_min: 0,
            row_count_max: 0,
            row_count_cumulative: 0,
            execution_time_mean_nanos: 0.0,
            row_count_mean: 0.0,
            execution_time_m2_nanos: 0.0,
            row_count_m2: 0.0,
            seq,
        }
    }

    /// `QueryEntry.update`.
    fn update(&mut self, time_nanos: i64, rows: i64) {
        self.count += 1;
        self.execution_time_min_nanos = time_nanos.min(self.execution_time_min_nanos);
        self.execution_time_max_nanos = time_nanos.max(self.execution_time_max_nanos);
        self.row_count_min = rows.min(self.row_count_min);
        self.row_count_max = rows.max(self.row_count_max);

        let n = self.count as f64;
        let row_delta = rows as f64 - self.row_count_mean;
        self.row_count_mean += row_delta / n;
        self.row_count_m2 += row_delta * (rows as f64 - self.row_count_mean);

        let time_delta = time_nanos as f64 - self.execution_time_mean_nanos;
        self.execution_time_mean_nanos += time_delta / n;
        self.execution_time_m2_nanos += time_delta * (time_nanos as f64 - self.execution_time_mean_nanos);

        self.execution_time_cumulative_nanos += time_nanos;
        self.row_count_cumulative += rows;
        self.last_update_time =
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default();
    }

    /// `getExecutionTimeStandardDeviation`: the population standard deviation.
    pub fn execution_time_standard_deviation(&self) -> f64 {
        (self.execution_time_m2_nanos / self.count as f64).sqrt()
    }

    /// `getRowCountStandardDeviation`.
    pub fn row_count_standard_deviation(&self) -> f64 {
        (self.row_count_m2 / self.count as f64).sqrt()
    }
}

/// `QueryStatisticsData`.
#[derive(Clone, Debug)]
pub struct QueryStatisticsData {
    map: HashMap<String, QueryEntry>,
    max_query_entries: i32,
    next_seq: u64,
}

impl QueryStatisticsData {
    pub fn new(max_query_entries: i32) -> Self {
        QueryStatisticsData { map: HashMap::new(), max_query_entries, next_seq: 0 }
    }

    pub fn set_max_query_entries(&mut self, n: i32) {
        self.max_query_entries = n;
    }

    fn sorted(&self) -> Vec<&QueryEntry> {
        let mut list: Vec<&QueryEntry> = self.map.values().collect();
        list.sort_by_key(|q| (q.last_update_time, q.seq));
        list
    }

    /// `getQueries`: the entries by update time, oldest first, cut to the maximum (H2's comment says "newest").
    pub fn queries(&self) -> Vec<QueryEntry> {
        let list = self.sorted();
        let n = list.len().min(self.max_query_entries.max(0) as usize);
        list[..n].iter().map(|q| (*q).clone()).collect()
    }

    /// `update`: ages the oldest third out once the map exceeds 1.5 times the maximum.
    pub fn update(&mut self, sql: &str, execution_time_nanos: i64, row_count: i64) {
        let seq = self.next_seq;
        let entry = self.map.entry(sql.to_string()).or_insert_with(|| QueryEntry::new(sql, seq));
        if entry.seq == seq {
            self.next_seq += 1;
        }
        entry.update(execution_time_nanos, row_count);
        if self.map.len() as f32 > self.max_query_entries as f32 * 1.5f32 {
            let oldest: Vec<String> =
                self.sorted().iter().take(self.map.len() / 3).map(|q| q.sql_statement.clone()).collect();
            for k in oldest {
                self.map.remove(&k);
            }
        }
    }
}
