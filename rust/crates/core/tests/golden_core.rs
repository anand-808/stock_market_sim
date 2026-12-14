//! Compares the core numerics and random numbers with Python/numpy (python/golden/gen_core.py).
use dcore::num::*;
use dcore::pyrand::{NpRng, PyRandom};
use serde_json::Value;

fn golden() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../golden/data/core.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("run python/golden/gen_core.py")).unwrap()
}

fn fl(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}
fn il(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect()
}

#[test]
fn python_random_sequences() {
    let g = golden();
    for seed in [0i64, 1, 7, 42, 12345, (1i64 << 40) + 3] {
        let s = &g[format!("py_{seed}")];
        let mut r = PyRandom::new(seed);
        assert_eq!((0..5).map(|_| r.random()).collect::<Vec<_>>(), fl(&s["random"]), "random {seed}");
        assert_eq!((0..5).map(|_| r.gauss(0.5, 2.0)).collect::<Vec<_>>(), fl(&s["gauss"]), "gauss {seed}");
        assert_eq!((0..3).map(|_| r.uniform(-1.0, 3.0)).collect::<Vec<_>>(), fl(&s["uniform"]));
        assert_eq!((0..6).map(|_| r.randint(0, 375)).collect::<Vec<_>>(), il(&s["randint"]));
        let seq = [1i64, 2, 3, 5, 8, 13, 21];
        assert_eq!((0..6).map(|_| *r.choice(&seq)).collect::<Vec<_>>(), il(&s["choice"]));
        assert_eq!((0..3).map(|_| r.normalvariate(1.0, 2.0)).collect::<Vec<_>>(), fl(&s["normalvariate"]));
        assert_eq!((0..3).map(|_| r.randint(0, 1i64 << 40)).collect::<Vec<_>>(), il(&s["big_randint"]));
    }
}

#[test]
fn numpy_generator_sequences() {
    let g = golden();
    for seed in [0u64, 1, 7, 42, 12345, (1u64 << 40) + 3] {
        let s = &g[format!("np_{seed}")];
        let mut r = NpRng::new(seed);
        assert_eq!(r.random_vec(5), fl(&s["random"]), "random {seed}");
        assert_eq!(r.standard_normal_vec(2000), fl(&s["standard_normal"]), "normal {seed}");
        assert_eq!((0..4).map(|_| r.uniform(-1.0, 1.0)).collect::<Vec<_>>(), fl(&s["uniform"]));
        assert_eq!((0..9).map(|_| r.integers(1, 40)).collect::<Vec<_>>(), il(&s["integers"]));
        assert_eq!(r.choice_indices(17, 11).into_iter().map(|x| x as i64).collect::<Vec<_>>(), il(&s["choice"]));
        assert_eq!((0..3).map(|_| r.normal(3.0, 0.5)).collect::<Vec<_>>(), fl(&s["normal"]));
        assert_eq!((0..3).map(|_| r.integers(0, 1i64 << 40)).collect::<Vec<_>>(), il(&s["big_integers"]));
    }
}

#[test]
fn reductions_and_rounding() {
    let g = golden();
    for case in g["arrays"].as_array().unwrap() {
        let a = fl(&case["a"]);
        assert_eq!(np_sum(&a), case["np_sum"].as_f64().unwrap(), "np_sum n={}", a.len());
        assert_eq!(py_sum(a.iter().copied()), case["py_sum"].as_f64().unwrap(), "py_sum n={}", a.len());
        assert_eq!(np_mean(&a), case["mean"].as_f64().unwrap());
        assert_eq!(np_median(&a), case["median"].as_f64().unwrap());
        let sd = np_std(&a, 0);
        let want = case["std"].as_f64().unwrap();
        assert!((sd - want).abs() <= 1e-12 * want.abs(), "std {sd} {want}");
        let qs = np_quantiles(&a, &[0.05, 0.1, 0.5, 0.9, 0.95, 1.0 / 3.0]);
        assert_eq!(qs, fl(&case["q"]), "quantiles n={}", a.len());
    }
    for r in g["rounds"].as_array().unwrap() {
        let (x, nd, want) = (r[0].as_f64().unwrap(), r[1].as_i64().unwrap() as i32, r[2].as_f64().unwrap());
        assert_eq!(py_round(x, nd), want, "round({x}, {nd})");
    }
}
