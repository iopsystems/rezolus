//! Compact matrix JSON for analysis clients. A series with no more points than
//! the budget keeps the PromQL shape. A longer one is reduced to buckets by
//! metriken-query's display bucket reducer, the one the viewer uses, at the
//! viewer's bucket width or, when that width gives more buckets than the
//! budget, a coarser width from the same calculation. Buckets carry the
//! reducer's uncertainty and interpolation fields. Non-finite values are left
//! out of the buckets and counted in `nonfinite_points`.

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
        #[serde(skip_serializing_if = "is_zero")]
        nonfinite_points: usize,
        band: [f64; 2],
    },
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// `s` without its non-finite values, and the parallel arrays' entries for
/// them, with the number removed. The reducer orders a bucket's values with
/// `partial_cmp(..).unwrap_or(Equal)`, so a NaN would leave the sort
/// unordered and its min and max wrong.
fn finite_only(s: &MatrixSample) -> (MatrixSample, usize) {
    let keep: Vec<bool> = s.values.iter().map(|(_, v)| v.is_finite()).collect();
    let dropped = keep.iter().filter(|k| !**k).count();
    let mut out = s.clone();
    if dropped == 0 {
        return (out, 0);
    }
    fn retain<T>(v: &mut Vec<T>, keep: &[bool]) {
        let mut i = 0;
        v.retain(|_| {
            i += 1;
            keep.get(i - 1).copied().unwrap_or(true)
        });
    }
    let n = keep.len();
    retain(&mut out.values, &keep);
    // A parallel array of another length is ignored by the reducer; leave it.
    if let Some(v) = out.intervals.as_mut().filter(|v| v.len() == n) {
        retain(v, &keep);
    }
    if let Some(v) = out.bands.as_mut().filter(|v| v.len() == n) {
        retain(v, &keep);
    }
    if let Some(v) = out.interpolated.as_mut().filter(|v| v.len() == n) {
        retain(v, &keep);
    }
    (out, dropped)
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
    let QueryResult::Matrix { result, notices } = result else {
        unreachable!()
    };
    // Only the series that are bucketed are filtered; the others are written
    // from `result` as they are.
    let (finite, nonfinite): (Vec<_>, Vec<_>) = result
        .iter()
        .map(|s| {
            if s.values.len() > opts.budget {
                finite_only(s)
            } else {
                (s.clone(), 0)
            }
        })
        .unzip();
    let finite = QueryResult::Matrix {
        result: finite,
        notices: Vec::new(),
    };
    let evaluated = Evaluated {
        source,
        result: &finite,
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
            .zip(&nonfinite)
            .map(|((s, display), nonfinite)| {
                if s.values.len() <= opts.budget {
                    Series::Raw(s)
                } else {
                    Series::Buckets {
                        metric: &s.metric,
                        buckets: display.points,
                        decimated: true,
                        bucket_width: width.expect("a positive window has a bucket width"),
                        raw_points: s.values.len(),
                        nonfinite_points: *nonfinite,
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
    use proptest::test_runner::TestCaseError;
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

    /// A series of exactly `budget` points is within the budget and stays raw
    /// while another series of the result is bucketed.
    #[test]
    fn a_series_of_exactly_budget_points_stays_raw() {
        let budget = 10;
        let at_budget = MatrixSample::new(
            HashMap::from([("s".into(), "at".into())]),
            (0..budget).map(|i| (i as f64, i as f64)).collect(),
        );
        let over = MatrixSample::new(
            HashMap::from([("s".into(), "over".into())]),
            (0..=budget).map(|i| (i as f64, i as f64)).collect(),
        );
        let result = QueryResult::Matrix {
            result: vec![at_budget.clone(), over],
            notices: Vec::new(),
        };
        let out: Value = serde_json::from_str(
            &encode(&result, 0.0, budget as f64, 1.0, &options(budget)).unwrap(),
        )
        .unwrap();
        assert_eq!(out["result"][0], serde_json::to_value(at_budget).unwrap());
        assert_eq!(out["result"][1]["decimated"], true);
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

    /// The bucket metriken-query's reducer puts a point at `t` in, for
    /// buckets of `width` aligned to its multiples: its private `bucket_of`.
    /// A point less than `max(1e-4, 1e-15 * t / width)` widths before a
    /// boundary goes in the bucket after it. At widths over 10^4 s that
    /// covers whole seconds, so `floor(t / width)` is not the rule.
    fn reducer_bucket(t: f64, width: f64) -> i64 {
        let q = t / width;
        (q + (q.abs() * 1e-15).max(1e-4)).floor() as i64
    }

    /// Points at `start` plus the running sum of `gap * step`, encoded over
    /// `[start, last point]`: every finite point lies within the min and max
    /// of the bucket the reducer puts it in, every bucket holds a point, and
    /// every non-finite point is counted in nonfinite_points instead. Returns
    /// the reported `bucket_width`.
    fn check_buckets(
        start: u64,
        step: u64,
        budget: usize,
        samples: &[(u64, f64)],
    ) -> Result<f64, TestCaseError> {
        let mut t = start;
        let values: Vec<_> = samples
            .iter()
            .map(|(gap, v)| {
                t += gap * step;
                (t as f64, *v)
            })
            .collect();
        let result = matrix(values.clone());
        let encoded = encode(
            &result,
            start as f64,
            t as f64,
            step as f64,
            &options(budget),
        )
        .unwrap();
        let out: Value = serde_json::from_str(&encoded).unwrap();
        let series = &out["result"][0];
        prop_assert_eq!(&series["decimated"], &json!(true));
        prop_assert_eq!(series["raw_points"].as_u64(), Some(values.len() as u64));
        let finite: Vec<_> = values.iter().filter(|(_, v)| v.is_finite()).collect();
        let nonfinite = values.len() - finite.len();
        prop_assert_eq!(
            series["nonfinite_points"].as_u64().unwrap_or(0),
            nonfinite as u64
        );
        let width = series["bucket_width"].as_f64().unwrap();
        let buckets = series["buckets"].as_array().unwrap();
        prop_assert!(buckets.len() <= budget);
        let mut covered = 0;
        let mut previous = None;
        for bucket in buckets {
            // A singleton keeps its own time and any other bucket is at its
            // left edge; the reducer's rule maps either to its bucket.
            let index = reducer_bucket(bucket["t"].as_f64().unwrap(), width);
            prop_assert!(previous < Some(index), "buckets out of order at {}", bucket);
            previous = Some(index);
            let members: Vec<_> = finite
                .iter()
                .filter(|(t, _)| reducer_bucket(*t, width) == index)
                .collect();
            prop_assert!(!members.is_empty(), "no point in {}", bucket);
            covered += members.len();
            // A non-finite min or max is a string in JSON, so as_f64 fails.
            let min = bucket["min"].as_f64();
            let max = bucket["max"].as_f64();
            prop_assert!(
                min.is_some() && max.is_some(),
                "non-finite extrema in {}",
                bucket
            );
            for (_, v) in members {
                prop_assert!(
                    min.unwrap() <= *v && *v <= max.unwrap(),
                    "{} outside {}",
                    v,
                    bucket
                );
            }
        }
        prop_assert_eq!(covered, finite.len());
        Ok(width)
    }

    /// A 7-bucket budget at a 19 s step. The width is 10241 s after one
    /// retry, and the point 990016 at 1771406251 is 1 s (9.8e-5 widths)
    /// before the boundary at 1771406252, so the reducer puts it in the
    /// bucket starting there, not the one `floor(t / width)` names.
    #[test]
    fn a_point_just_before_a_boundary_is_checked_in_the_reducers_bucket() {
        const SAMPLES: &str = "6:0 9:0 9:0 6:0 4:0 6:0 8:0 8:0 5:0 9:7 9:137340 7:-850920 6:317861 3:inf \
         8:NaN 7:629539 6:338168 6:558892 3:-inf 1:-185704 6:-527389 4:405382 \
         7:-466628 1:864122 7:-124548 8:-861554 7:955343 9:572501 7:338879 7:273070 \
         9:-inf 3:-498733 5:NaN 3:-454405 1:807821 6:NaN 6:inf 1:685614 1:-66638 \
         4:NaN 8:-379599 3:-447208 6:153578 7:-779643 3:-87291 2:-20131 2:-739193 \
         1:inf 7:757752 4:NaN 6:948831 9:-298326 2:-210755 8:531743 5:NaN 7:293522 \
         9:inf 8:217485 4:282011 5:inf 3:-220486 6:819431 8:-801746 3:-368993 6:-inf \
         1:966231 1:-inf 8:723673 4:-748223 1:-454159 5:977901 2:560329 5:786676 \
         4:773987 4:57944 5:476345 6:-801280 8:-329962 1:-98907 3:516661 2:-945520 \
         7:-22172 8:593158 3:289289 8:925395 5:138401 4:-inf 3:-83462 5:-198527 \
         6:-509518 5:-inf 2:-400530 3:489325 4:-792487 4:-987083 1:-860765 5:-inf \
         3:558030 7:NaN 2:NaN 3:-506751 1:733667 8:NaN 1:961851 8:728401 4:-55956 \
         7:inf 8:-849679 6:183766 2:-114939 4:676243 3:NaN 9:NaN 5:468121 1:inf \
         9:-666415 5:-913950 4:-40691 6:NaN 5:-310639 9:inf 9:inf 5:303641 1:-569226 \
         1:-490108 3:884659 9:-inf 4:-838910 2:-inf 7:-inf 1:NaN 7:NaN 2:NaN 7:746679 \
         8:950121 7:-265740 9:inf 2:153241 1:-934811 9:-inf 2:inf 5:-884215 4:633860 \
         4:-742154 3:-51858 9:317274 6:-558242 2:NaN 3:41160 5:-321214 1:-305975 \
         8:-inf 5:227054 6:NaN 5:NaN 7:-inf 6:-inf 7:-377559 2:-172564 7:inf 9:301040 \
         2:-inf 4:-454859 2:-inf 8:-210633 2:NaN 3:NaN 7:334426 2:-inf 1:-203183 \
         2:996285 3:-252834 5:-547447 9:-200649 6:inf 6:-385468 1:-497679 6:-549153 \
         8:26749 8:134967 2:-950770 4:-475407 9:-924335 3:889636 1:67329 9:NaN \
         2:-137529 2:862691 3:-inf 9:612825 2:-231818 2:829797 9:-455965 1:-442519 \
         9:-888528 5:120910 1:-inf 1:537653 2:NaN 7:-162474 7:NaN 1:inf 6:6249 \
         7:656118 3:288630 2:NaN 8:588235 8:782190 7:-897431 9:-82936 7:924074 \
         9:484997 8:-524241 3:-570420 9:178516 2:658215 6:-723963 1:417932 5:912493 \
         7:-803910 1:-596285 5:496359 1:-inf 5:-519559 9:-693600 1:-inf 4:-inf \
         8:73528 6:-inf 3:317413 3:15825 2:-inf 3:-inf 1:NaN 6:-inf 7:-581570 \
         6:-523602 4:357699 8:-245952 8:-576021 5:689864 8:NaN 7:-205929 4:-926400 \
         4:-inf 2:95097 9:-299810 3:298522 2:440751 2:-368771 3:-556264 2:-243220 \
         1:-817096 8:-338155 3:568241 2:973786 9:NaN 6:-981940 4:733271 3:93136 \
         6:-956167 9:634824 2:-405149 9:-556639 1:-228797 5:NaN 5:inf 5:-190524 \
         4:767913 4:569399 1:inf 9:-inf 1:-548495 2:323508 6:587638 9:NaN 9:inf 3:NaN \
         8:343208 1:744782 8:NaN 9:102468 9:489622 4:-inf 3:-52031 1:547977 4:-365462 \
         5:403807 6:-551967 6:450301 1:-982827 2:872384 4:190743 4:NaN 4:334149 \
         8:-637377 6:inf 6:615456 1:245590 5:977569 2:-457030 7:inf 9:797553 3:-42030 \
         9:-893969 4:477289 8:656684 8:35381 1:134861 6:347683 1:-inf 7:-940172 \
         2:667293 4:662476 7:-139637 4:-822635 5:NaN 6:-91151 6:NaN 9:NaN 5:inf \
         5:-116364 3:-inf 6:NaN 2:-inf 5:830768 2:828721 4:-558322 5:inf 3:861444 \
         3:-316423 7:618997 4:674868 6:181360 4:NaN 7:-843608 4:inf 5:NaN 8:313339 \
         3:144047 3:-986744 1:939886 9:-289567 1:NaN 8:172590 8:163314 6:813522 3:inf \
         7:522759 8:376126 8:749926 6:595506 5:-736470 2:-557355 8:580553 5:92857 \
         8:740645 4:-inf 6:NaN 6:-294108 9:-17164 7:271256 6:-72939 3:NaN 1:865294 \
         6:688154 5:351271 4:inf 9:990016 5:-920227 2:-inf 4:-522311 7:-819520 6:-inf \
         7:-683541 6:964199 5:-887541 7:-460731 6:-393309";
        let samples: Vec<(u64, f64)> = SAMPLES
            .split_whitespace()
            .map(|s| {
                let (gap, v) = s.split_once(':').unwrap();
                (gap.parse().unwrap(), v.parse().unwrap())
            })
            .collect();
        assert_eq!(samples.len(), 379);
        let (t, width) = (1771406251.0, 10241.0);
        assert_eq!(reducer_bucket(t, width), (t / width).floor() as i64 + 1);
        assert_eq!(check_buckets(1771371481, 19, 7, &samples).unwrap(), width);
    }

    /// One bucket for the whole series: a budget of 1 at a 12 s step from
    /// 1727956772. The span is 21636 s, so the bucket is 43200 s wide and the
    /// reducer's tolerance is 4.32 s. The first point, at 1727956796, is 4 s
    /// before the boundary at 1727956800 = 39999 * 43200, so the reducer puts
    /// it in the bucket starting there; `floor(t / width)` would leave it out
    /// and count 47 of the 48 finite points.
    #[test]
    fn the_first_point_just_before_the_only_buckets_edge_is_in_it() {
        let samples: Vec<(u64, f64)> = [(2, 0.0), (1, 0.0)]
            .into_iter()
            .chain(std::iter::repeat_n((9, 0.0), 46))
            .chain(std::iter::repeat_n((9, f64::NAN), 154))
            .collect();
        let (t, width) = (1727956796.0, 43200.0);
        assert_eq!(reducer_bucket(t, width), (t / width).floor() as i64 + 1);
        assert_eq!(check_buckets(1727956772, 12, 1, &samples).unwrap(), width);
    }

    proptest! {
        #[test]
        fn bucket_extrema_bracket_every_raw_point(
            start in 1_700_000_000u64..1_800_000_000,
            step in 1u64..20,
            budget in 1usize..50,
            samples in prop::collection::vec(
                (
                    1u64..10,
                    prop_oneof![
                        8 => (-1_000_000i64..1_000_000).prop_map(|v| v as f64),
                        1 => Just(f64::NAN),
                        1 => Just(f64::INFINITY),
                        1 => Just(f64::NEG_INFINITY),
                    ],
                ),
                51..400,
            ),
        ) {
            check_buckets(start, step, budget, &samples)?;
        }
    }
}
