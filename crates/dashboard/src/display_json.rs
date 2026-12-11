//! Compact matrix JSON for analysis clients. Small series retain the PromQL
//! shape; large ones use the viewer's display buckets, including uncertainty
//! and interpolation provenance.

use metriken_query::display::bucket_width;
use metriken_query::{
    DisplayOptions, DisplayResult, EnvPoint, MatrixSample, MetricsSource, Notice, QueryError,
    QueryOptions, QueryResult,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

// The streaming reducer is private to metriken-query. Its public MetricsSource
// default display method reduces query_range_opts, so expose the already
// evaluated, trimmed result through that method. All metadata still belongs to
// the original source, and no query is evaluated a second time.
struct Evaluated<'a> {
    source: &'a dyn MetricsSource,
    result: &'a QueryResult,
}

macro_rules! forward_metadata {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(fn $name(&self $(, $arg: $ty)*) -> $ret {
            self.source.$name($($arg),*)
        })*
    };
}

impl MetricsSource for Evaluated<'_> {
    fn query_range_opts(
        &self,
        _expr: &str,
        _start: f64,
        _end: f64,
        _step: f64,
        _opts: &QueryOptions,
    ) -> Result<QueryResult, QueryError> {
        Ok(self.result.clone())
    }

    forward_metadata! {
        fn query(&self, expr: &str, time: Option<f64>) -> Result<QueryResult, QueryError>;
        fn columns(&self, query: &str) -> Result<HashSet<String>, QueryError>;
        fn time_range(&self) -> Option<(f64, f64)>;
        fn time_range_ns(&self) -> Option<(u64, u64)>;
        fn interval(&self) -> f64;
        fn source(&self) -> String;
        fn version(&self) -> String;
        fn filename(&self) -> Option<String>;
        fn metadata_get(&self, key: &str) -> Option<String>;
        fn file_metadata(&self) -> HashMap<String, String>;
        fn counter_names(&self) -> Vec<String>;
        fn gauge_names(&self) -> Vec<String>;
        fn histogram_names(&self) -> Vec<String>;
        fn counter_labels(&self, name: &str) -> Vec<BTreeMap<String, String>>;
        fn gauge_labels(&self, name: &str) -> Vec<BTreeMap<String, String>>;
        fn histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>>;
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Series<'a> {
    Raw(&'a MatrixSample),
    Buckets {
        metric: &'a HashMap<String, String>,
        buckets: Vec<EnvPoint>,
        decimated: bool,
        bucket_width: f64,
        raw_points: usize,
        band: [f64; 2],
    },
}

#[derive(Serialize)]
struct Matrix<'a> {
    #[serde(rename = "resultType")]
    result_type: &'static str,
    result: Vec<Series<'a>>,
    #[serde(skip_serializing_if = "<[Notice]>::is_empty")]
    notices: &'a [Notice],
}

/// Whether any matrix series needs display buckets. Zero disables decimation,
/// as in [`DisplayOptions`]. Other result types pass through unchanged.
pub fn needs_decimation(result: &QueryResult, budget: usize) -> bool {
    budget > 0
        && matches!(result, QueryResult::Matrix { result, .. }
            if result.iter().any(|s| s.values.len() > budget))
}

/// Encode a windowed query result. Use the same width calculation and streaming
/// reducer as `query_range_display_opts`, after the caller has trimmed its
/// window. Series fitting the budget retain all their original fields.
///
/// Epoch alignment can give the viewer budget + 1 buckets. If necessary, ask
/// the shared width calculation for a coarser width until the strict JSON
/// budget fits; never drop a boundary bucket or compute its edges separately.
pub fn encode_query_json(
    source: &dyn MetricsSource,
    result: &QueryResult,
    start: f64,
    end: f64,
    step: f64,
    opts: &DisplayOptions,
) -> serde_json::Result<String> {
    if !needs_decimation(result, opts.budget) {
        return if matches!(result, QueryResult::Matrix { .. }) {
            serde_json::to_string(result)
        } else {
            serde_json::to_string_pretty(result)
        };
    }
    let evaluated = Evaluated { source, result };
    let QueryResult::Matrix { result, notices } = result else {
        unreachable!()
    };
    let mut span = (end - start).max(step);
    let mut width = bucket_width(start, start + span, step, opts.budget);
    let result = loop {
        let display = evaluated
            .query_range_display("", start, start + span, step, opts)
            .expect("an evaluated result needs no further query");
        let DisplayResult::Series {
            result: display, ..
        } = display
        else {
            unreachable!()
        };
        let series: Vec<_> = result
            .iter()
            .zip(display)
            .map(|(s, display)| {
                if s.values.len() <= opts.budget {
                    Series::Raw(s)
                } else {
                    Series::Buckets {
                        metric: &s.metric,
                        buckets: display.points,
                        decimated: true,
                        bucket_width: width.expect("a positive window has a bucket width"),
                        raw_points: s.values.len(),
                        band: opts.band,
                    }
                }
            })
            .collect();
        if series.iter().all(|s| match s {
            Series::Raw(_) => true,
            Series::Buckets { buckets, .. } => buckets.len() <= opts.budget,
        }) {
            break series;
        }
        span *= 2.0;
        width = bucket_width(start, start + span, step, opts.budget);
    };
    serde_json::to_string(&Matrix {
        result_type: "matrix",
        result,
        notices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken_query::Notice;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    fn encode(
        result: &QueryResult,
        start: f64,
        end: f64,
        step: f64,
        opts: &DisplayOptions,
    ) -> serde_json::Result<String> {
        encode_query_json(
            &metriken_query::MemoryStore::builder().build(),
            result,
            start,
            end,
            step,
            opts,
        )
    }

    fn matrix(values: Vec<(f64, f64)>) -> QueryResult {
        QueryResult::Matrix {
            result: vec![MatrixSample::new(HashMap::new(), values)],
            notices: Vec::new(),
        }
    }

    fn options(budget: usize) -> DisplayOptions {
        DisplayOptions {
            budget,
            ..Default::default()
        }
    }

    #[test]
    fn small_matrices_are_byte_identical_including_provenance_and_nonfinite_values() {
        let series = MatrixSample::new(
            HashMap::from([("__name__".into(), "jobs".into())]),
            vec![(1.0, 3.0), (2.0, f64::INFINITY), (3.0, f64::NAN)],
        )
        .with_intervals(Some(vec![(2.0, 4.0); 3]))
        .with_bands(Some(vec![Some((2.0, 4.0)), None, None]))
        .with_interpolated(Some(vec![false, true, false]));
        let result = QueryResult::Matrix {
            result: vec![series],
            notices: vec![Notice::Unknown],
        };
        for budget in [0, 3, 200] {
            assert_eq!(
                encode(&result, 1.0, 3.0, 1.0, &options(budget)).unwrap(),
                serde_json::to_string(&result).unwrap(),
            );
        }
    }

    #[test]
    fn mixed_series_preserve_small_series_and_notices() {
        let short = MatrixSample::new(HashMap::new(), vec![(1.0, 42.0)]);
        let long = MatrixSample::new(
            HashMap::new(),
            (1..=100).map(|i| (i as f64, i as f64)).collect(),
        )
        .with_bands(Some(vec![Some((1.0, 101.0)); 100]))
        .with_interpolated(Some(vec![true; 100]));
        let result = QueryResult::Matrix {
            result: vec![short.clone(), long],
            notices: vec![Notice::Unknown],
        };
        let out: Value =
            serde_json::from_str(&encode(&result, 1.0, 100.0, 1.0, &options(10)).unwrap()).unwrap();
        assert_eq!(out["resultType"], "matrix");
        assert_eq!(out["result"][0], serde_json::to_value(short).unwrap());
        assert_eq!(out["notices"], json!([Notice::Unknown]));
        let series = &out["result"][1];
        assert_eq!(series["decimated"], true);
        assert!(series["values"].is_null());
        for bucket in series["buckets"].as_array().unwrap() {
            assert_eq!(bucket["unc_lo"], 1.0);
            assert_eq!(bucket["unc_hi"], 101.0);
            assert_eq!(bucket["interpolated"], true);
        }
    }

    #[test]
    fn band_controls_inner_quantiles_without_changing_extrema() {
        let result = matrix((0..100).map(|i| (i as f64, i as f64)).collect());
        let opts = DisplayOptions {
            band: [0.0, 1.0],
            ..options(5)
        };
        let out: Value =
            serde_json::from_str(&encode(&result, 0.0, 99.0, 1.0, &opts).unwrap()).unwrap();
        assert_eq!(out["result"][0]["band"], json!([0.0, 1.0]));
        for bucket in out["result"][0]["buckets"].as_array().unwrap() {
            assert_eq!(bucket["min"], bucket["lo"]);
            assert_eq!(bucket["max"], bucket["hi"]);
        }
    }

    #[test]
    fn exact_budget_handles_epoch_alignment_and_one_bucket() {
        // A viewer width of 1 s would give 201 buckets, including both ends.
        let result = matrix((0..=200).map(|i| (i as f64, i as f64)).collect());
        for budget in [1, 2, 200] {
            let out: Value =
                serde_json::from_str(&encode(&result, 0.0, 200.0, 1.0, &options(budget)).unwrap())
                    .unwrap();
            assert!(out["result"][0]["buckets"].as_array().unwrap().len() <= budget);
        }
    }

    #[test]
    fn vectors_and_scalars_keep_their_original_json() {
        for result in [
            QueryResult::Scalar {
                result: (1.0, f64::INFINITY),
                notices: vec![],
            },
            QueryResult::Vector {
                result: vec![metriken_query::Sample::new(HashMap::new(), (1.0, 3.0))],
                notices: vec![Notice::Unknown],
            },
        ] {
            assert_eq!(
                encode(&result, 0.0, 1000.0, 1.0, &options(1)).unwrap(),
                serde_json::to_string_pretty(&result).unwrap(),
            );
        }
    }

    proptest! {
        #[test]
        fn bucket_extrema_bracket_every_raw_point(
            start in 1_700_000_000u64..1_800_000_000,
            step in 1u64..20,
            budget in 1usize..50,
            samples in prop::collection::vec((1u64..10, -1_000_000i64..1_000_000), 51..400),
        ) {
            let mut t = start;
            let values: Vec<_> = samples.iter().map(|(gap, v)| {
                t += gap * step;
                (t as f64, *v as f64)
            }).collect();
            let result = matrix(values.clone());
            let encoded = encode(&result, start as f64, t as f64, step as f64, &options(budget)).unwrap();
            let out: Value = serde_json::from_str(&encoded).unwrap();
            let series = &out["result"][0];
            prop_assert_eq!(&series["decimated"], &json!(true));
            let width = series["bucket_width"].as_f64().unwrap();
            let buckets = series["buckets"].as_array().unwrap();
            prop_assert!(buckets.len() <= budget);
            let mut covered = 0;
            for bucket in buckets {
                // A singleton keeps its own time; normalize it to its interval.
                let left = (bucket["t"].as_f64().unwrap() / width).floor() * width;
                let members: Vec<_> = values.iter().filter(|(t, _)| *t >= left && *t < left + width).collect();
                prop_assert!(!members.is_empty());
                covered += members.len();
                let min = bucket["min"].as_f64().unwrap();
                let max = bucket["max"].as_f64().unwrap();
                for (_, v) in members {
                    prop_assert!(min <= *v && *v <= max);
                }
            }
            prop_assert_eq!(covered, values.len());
        }
    }
}
