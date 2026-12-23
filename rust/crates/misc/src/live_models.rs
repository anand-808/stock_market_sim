//! The algo's trained trade models as the desk server runs them (live_models.py): plain loops, no LightGBM or
//! PyTorch.
//!
//! * [`TreeModel`]: a LightGBM regression model (numerical splits) as flat arrays;
//! * [`MlpModel`]: the trade labs' network (Linear 128 - ReLU - Linear 64 - ReLU - Linear 1, dropout off) with
//!   its input scaler, one or more seeds averaged.
//!
//! The files are `optionselling/trained/algo_models/<name>.json` (meta) and `<name>.npz` (arrays); Bank Nifty's
//! are under `trained/banknifty/algo_models/`. A copy on
//! disk under the trained folder wins; otherwise the copies built into the binary are read. [`cached`] loads
//! each model once. Left out: `export_tree` and `export_mlp` (laptop only: they read a LightGBM booster or
//! PyTorch networks).

use flate2::read::DeflateDecoder;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The four shipped models.
pub const NAMES: [&str; 4] = ["intraday", "btst", "btst_v2", "multiday"];

macro_rules! embedded_models {
    ($fn_name:ident, $dir:literal, $($name:literal),* $(,)?) => {
        /// The built-in copy of (`<name>.json`, `<name>.npz`).
        fn $fn_name(name: &str) -> Option<(&'static str, &'static [u8])> {
            match name {
                $($name => Some((
                    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/", $dir, "algo_models/", $name, ".json")),
                    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/", $dir, "algo_models/", $name, ".npz")),
                )),)*
                _ => None,
            }
        }
    };
}

embedded_models!(embedded_nifty, "", "intraday", "btst", "btst_v2", "multiday", "multiday_v2", "chart");
// Bank Nifty: no second multi-day model (built and tested on Nifty only). Its BTST v2 is trained on its own history.
// Both have the chart model (opening::chart_live; not a LiveModel, read with `raw_parts`).
embedded_models!(embedded_banknifty, "banknifty/", "intraday", "btst", "btst_v2", "btst_v2_tree", "multiday", "chart");

/// The built-in copy for the process's underlying.
fn embedded(name: &str) -> Option<(&'static str, &'static [u8])> {
    match dcore::underlyings::active().key {
        "nifty" => embedded_nifty(name),
        "banknifty" => embedded_banknifty(name),
        // the selector's indices: only models trained on their own history, from disk
        _ => None,
    }
}

/// `FOLDER`: algo_models under the underlying's model folder on disk (trained/algo_models for Nifty,
/// trained/banknifty/algo_models for Bank Nifty), if there is one.
pub fn folder() -> Option<PathBuf> {
    dcore::trained::models_dir().map(|d| d.join("algo_models"))
}

// ---- npz (a zip of .npy files) ---------------------------------------------------------------------------

/// One array of an .npy file: its shape and values (as f64 or i64, whichever the dtype is).
#[derive(Clone, Debug, PartialEq)]
pub struct NpyArray {
    pub shape: Vec<usize>,
    pub data: NpyData,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NpyData {
    F64(Vec<f64>),
    I64(Vec<i64>),
}

impl NpyArray {
    pub fn f64s(&self) -> Vec<f64> {
        match &self.data {
            NpyData::F64(v) => v.clone(),
            NpyData::I64(v) => v.iter().map(|&x| x as f64).collect(),
        }
    }

    pub fn i64s(&self) -> Vec<i64> {
        match &self.data {
            NpyData::F64(v) => v.iter().map(|&x| x as i64).collect(),
            NpyData::I64(v) => v.clone(),
        }
    }
}

fn u16_at(b: &[u8], i: usize) -> Result<usize, String> {
    b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize).ok_or_else(|| "zip: truncated".to_string())
}

fn u32_at(b: &[u8], i: usize) -> Result<usize, String> {
    b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize).ok_or_else(|| "zip: truncated".to_string())
}

/// The files of a zip archive (stored or deflated, no zip64 central directory), in their order.
pub fn read_zip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let eocd = (0..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes[i..].starts_with(b"PK\x05\x06"))
        .ok_or("zip: no end of central directory")?;
    let count = u16_at(bytes, eocd + 10)?;
    let mut at = u32_at(bytes, eocd + 16)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if !bytes.get(at..).is_some_and(|b| b.starts_with(b"PK\x01\x02")) {
            return Err("zip: bad central directory".into());
        }
        let method = u16_at(bytes, at + 10)?;
        let csize = u32_at(bytes, at + 20)?;
        let usize_ = u32_at(bytes, at + 24)?;
        let (nlen, xlen, clen) = (u16_at(bytes, at + 28)?, u16_at(bytes, at + 30)?, u16_at(bytes, at + 32)?);
        let local = u32_at(bytes, at + 42)?;
        let name = String::from_utf8_lossy(bytes.get(at + 46..at + 46 + nlen).ok_or("zip: truncated")?).into_owned();
        at += 46 + nlen + xlen + clen;
        if csize == 0xFFFF_FFFF || usize_ == 0xFFFF_FFFF || local == 0xFFFF_FFFF {
            return Err(format!("zip: {name} needs zip64, not supported"));
        }
        if !bytes.get(local..).is_some_and(|b| b.starts_with(b"PK\x03\x04")) {
            return Err(format!("zip: bad local header of {name}"));
        }
        let start = local + 30 + u16_at(bytes, local + 26)? + u16_at(bytes, local + 28)?;
        let raw = bytes.get(start..start + csize).ok_or("zip: truncated data")?;
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                let mut v = Vec::with_capacity(usize_);
                DeflateDecoder::new(raw).read_to_end(&mut v).map_err(|e| format!("zip: {name}: {e}"))?;
                v
            }
            m => return Err(format!("zip: {name}: compression {m} not supported")),
        };
        if data.len() != usize_ {
            return Err(format!("zip: {name}: {} bytes, expected {usize_}", data.len()));
        }
        out.push((name, data));
    }
    Ok(out)
}

fn header_value<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let i = header.find(&format!("'{key}':"))? + key.len() + 3;
    Some(header[i..].trim_start())
}

/// One .npy file (format 1.0-3.0, C order, little-endian f8/f4/i8/i4/i2/i1/u1/b1).
pub fn read_npy(b: &[u8]) -> Result<NpyArray, String> {
    if !b.starts_with(b"\x93NUMPY") || b.len() < 10 {
        return Err("npy: bad magic".into());
    }
    let (hlen, hstart) = match b[6] {
        1 => (u16_at(b, 8)?, 10),
        2 | 3 => (u32_at(b, 8)?, 12),
        v => return Err(format!("npy: version {v} not supported")),
    };
    let header = std::str::from_utf8(b.get(hstart..hstart + hlen).ok_or("npy: truncated header")?).map_err(|e| e.to_string())?;
    let descr = header_value(header, "descr").and_then(|s| s.strip_prefix('\'')).and_then(|s| s.split('\'').next()).ok_or("npy: no descr")?;
    if header_value(header, "fortran_order").is_some_and(|s| s.starts_with("True")) {
        return Err("npy: Fortran order not supported".into());
    }
    let shape_s = header_value(header, "shape").and_then(|s| s.strip_prefix('(')).and_then(|s| s.split(')').next()).ok_or("npy: no shape")?;
    let shape: Vec<usize> = shape_s
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<usize>().map_err(|e| format!("npy: shape {shape_s}: {e}")))
        .collect::<Result<_, _>>()?;
    let n: usize = shape.iter().product();
    let body = &b[hstart + hlen..];
    let take = |w: usize| -> Result<&[u8], String> {
        body.get(..n * w).ok_or_else(|| format!("npy: {} bytes of data, expected {}", body.len(), n * w))
    };
    let data = match descr {
        "<f8" => NpyData::F64(take(8)?.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect()),
        "<f4" => NpyData::F64(take(4)?.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap()) as f64).collect()),
        "<i8" => NpyData::I64(take(8)?.chunks_exact(8).map(|c| i64::from_le_bytes(c.try_into().unwrap())).collect()),
        "<i4" => NpyData::I64(take(4)?.chunks_exact(4).map(|c| i32::from_le_bytes(c.try_into().unwrap()) as i64).collect()),
        "<i2" => NpyData::I64(take(2)?.chunks_exact(2).map(|c| i16::from_le_bytes(c.try_into().unwrap()) as i64).collect()),
        "|i1" => NpyData::I64(take(1)?.iter().map(|&c| c as i8 as i64).collect()),
        "|u1" | "|b1" => NpyData::I64(take(1)?.iter().map(|&c| c as i64).collect()),
        d => return Err(format!("npy: dtype {d} not supported")),
    };
    Ok(NpyArray { shape, data })
}

/// `np.load(path)` of an .npz: name (without .npy) -> array, in the archive's order.
pub fn read_npz(bytes: &[u8]) -> Result<Vec<(String, NpyArray)>, String> {
    read_zip(bytes)?
        .into_iter()
        .map(|(name, data)| {
            let key = name.strip_suffix(".npy").unwrap_or(&name).to_string();
            read_npy(&data).map(|a| (key, a)).map_err(|e| format!("{name}: {e}"))
        })
        .collect()
}

// ---- the models ----------------------------------------------------------------------------------------

/// Sum of the trees' leaves (LightGBM's raw score; for its regression objectives that is the prediction).
#[derive(Clone, Debug, PartialEq)]
pub struct TreeModel {
    pub features: Vec<String>,
    pub meta: Value,
    pub feat: Vec<usize>,
    pub thr: Vec<f64>,
    /// a node index >= 0 is a split, -1 - k is leaf k
    pub left: Vec<i64>,
    pub right: Vec<i64>,
    pub dleft: Vec<bool>,
    /// missing type: 0 None (NaN counts as 0), 1 Zero (NaN and 0 take the default side), 2 NaN
    pub miss: Vec<i8>,
    pub leaf: Vec<f64>,
    pub roots: Vec<i64>,
}

impl TreeModel {
    pub fn new(features: Vec<String>, arrays: &HashMap<String, NpyArray>, meta: Value) -> Result<TreeModel, String> {
        let get = |k: &str| arrays.get(k).ok_or_else(|| format!("tree model: no array {k}"));
        Ok(TreeModel {
            features,
            meta,
            feat: get("feat")?.i64s().into_iter().map(|v| v as usize).collect(),
            thr: get("thr")?.f64s(),
            left: get("left")?.i64s(),
            right: get("right")?.i64s(),
            dleft: get("dleft")?.i64s().into_iter().map(|v| v != 0).collect(),
            miss: get("miss")?.i64s().into_iter().map(|v| v as i8).collect(),
            leaf: get("leaf")?.f64s(),
            roots: get("roots")?.i64s(),
        })
    }

    /// One row (len(features) values).
    pub fn predict_one(&self, x: &[f64]) -> f64 {
        let mut total = 0.0;
        for &root in &self.roots {
            let mut node = root;
            while node >= 0 {
                let k = node as usize;
                let v = x[self.feat[k]];
                let nan = v.is_nan();
                let go_left = match self.miss[k] {
                    2 if nan => self.dleft[k],
                    1 if nan || v == 0.0 => self.dleft[k],
                    _ => (if nan { 0.0 } else { v }) <= self.thr[k],
                };
                node = if go_left { self.left[k] } else { self.right[k] };
            }
            total += self.leaf[(-1 - node) as usize];
        }
        total
    }
}

/// One seed's network and its input scaler (weights row-major, as torch keeps them: out x in).
#[derive(Clone, Debug, PartialEq)]
pub struct Net {
    pub mean: Vec<f64>,
    pub std: Vec<f64>,
    pub w0: Vec<f64>,
    pub b0: Vec<f64>,
    pub w1: Vec<f64>,
    pub b1: Vec<f64>,
    pub w2: Vec<f64>,
    pub b2: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MlpModel {
    pub features: Vec<String>,
    pub nets: Vec<Net>,
    pub meta: Value,
}

/// `max(x @ w.T + b, 0)` for one row; `w` is out x len(x).
fn dense_relu(x: &[f64], w: &[f64], b: &[f64], relu: bool) -> Vec<f64> {
    let n = x.len();
    b.iter()
        .enumerate()
        .map(|(o, &bo)| {
            let row = &w[o * n..(o + 1) * n];
            let mut s = 0.0;
            for (a, c) in x.iter().zip(row) {
                s += a * c;
            }
            let v = s + bo;
            if relu {
                // np.maximum(v, 0.0): NaN stays NaN
                if v.is_nan() || v > 0.0 {
                    v
                } else {
                    0.0
                }
            } else {
                v
            }
        })
        .collect()
}

impl MlpModel {
    pub fn predict_one(&self, x: &[f64]) -> f64 {
        let mut out = 0.0;
        for n in &self.nets {
            let z: Vec<f64> = x
                .iter()
                .zip(n.mean.iter().zip(&n.std))
                .map(|(&v, (&m, &s))| {
                    let t = (v - m) / s;
                    if t.is_nan() {
                        0.0
                    } else {
                        t.clamp(-8.0, 8.0)
                    }
                })
                .collect();
            let h = dense_relu(&z, &n.w0, &n.b0, true);
            let h = dense_relu(&h, &n.w1, &n.b1, true);
            out += dense_relu(&h, &n.w2, &n.b2, false)[0];
        }
        out / self.nets.len() as f64
    }
}

/// A loaded model: TreeModel or MLPModel.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveModel {
    Tree(TreeModel),
    Mlp(MlpModel),
}

impl LiveModel {
    pub fn features(&self) -> &[String] {
        match self {
            LiveModel::Tree(t) => &t.features,
            LiveModel::Mlp(m) => &m.features,
        }
    }

    pub fn meta(&self) -> &Value {
        match self {
            LiveModel::Tree(t) => &t.meta,
            LiveModel::Mlp(m) => &m.meta,
        }
    }

    pub fn predict_one(&self, x: &[f64]) -> f64 {
        match self {
            LiveModel::Tree(t) => t.predict_one(x),
            LiveModel::Mlp(m) => m.predict_one(x),
        }
    }

    /// `predict(X)`: X row-major, rows x len(features).
    pub fn predict(&self, x: &[f64]) -> Vec<f64> {
        let k = self.features().len().max(1);
        x.chunks(k).map(|row| self.predict_one(row)).collect()
    }
}

/// A model from its meta JSON text and npz bytes.
pub fn from_parts(meta_text: &str, npz: &[u8]) -> Result<LiveModel, String> {
    let meta: Value = serde_json::from_str(meta_text).map_err(|e| format!("model meta: {e}"))?;
    let features: Vec<String> = meta["features"]
        .as_array()
        .ok_or("model meta: no features")?
        .iter()
        .map(|f| f.as_str().map(str::to_string).ok_or("model meta: a feature is not text"))
        .collect::<Result<_, _>>()?;
    let arrays: HashMap<String, NpyArray> = read_npz(npz)?.into_iter().collect();
    if meta["kind"].as_str() == Some("tree") {
        return Ok(LiveModel::Tree(TreeModel::new(features, &arrays, meta)?));
    }
    let seeds = meta["seeds"].as_u64().ok_or("model meta: no seeds")? as usize;
    let mut nets = Vec::with_capacity(seeds);
    for j in 0..seeds {
        let get = |k: &str| arrays.get(&format!("{j}_{k}")).map(NpyArray::f64s).ok_or_else(|| format!("mlp model: no array {j}_{k}"));
        nets.push(Net {
            mean: get("mean")?,
            std: get("std")?,
            w0: get("w0")?,
            b0: get("b0")?,
            w1: get("w1")?,
            b1: get("b1")?,
            w2: get("w2")?,
            b2: get("b2")?,
        });
    }
    Ok(LiveModel::Mlp(MlpModel { features, nets, meta }))
}

/// `load(name, folder)`: the model saved as `name`, or None when it has not been exported. With `folder`
/// None: the files on disk under the trained folder when both are there, else the built-in copy.
pub fn load(name: &str, folder_: Option<&Path>) -> Result<Option<LiveModel>, String> {
    let disk = match folder_ {
        Some(f) => Some(f.to_path_buf()),
        None => folder(),
    };
    if let Some(dir) = disk {
        let (meta_path, arr_path) = (dir.join(format!("{name}.json")), dir.join(format!("{name}.npz")));
        if meta_path.exists() && arr_path.exists() {
            let text = std::fs::read_to_string(&meta_path).map_err(|e| format!("{}: {e}", meta_path.display()))?;
            let bytes = std::fs::read(&arr_path).map_err(|e| format!("{}: {e}", arr_path.display()))?;
            return from_parts(&text, &bytes).map(Some);
        }
        if folder_.is_some() {
            return Ok(None);
        }
    }
    match embedded(name) {
        Some((text, bytes)) => from_parts(text, bytes).map(Some),
        None => Ok(None),
    }
}

/// Whether the process's index has a model saved as `name` (on disk or built in), without reading it.
pub fn present(name: &str) -> bool {
    let on_disk = |d: PathBuf| d.join(format!("{name}.json")).exists() && d.join(format!("{name}.npz")).exists();
    folder().map(on_disk).unwrap_or(false) || embedded(name).is_some()
}

/// The meta text and npz bytes saved as `name` (the files on disk under the trained folder when both are there,
/// else the built-in copy), for models other than the tree and MLP ones (the chart model).
pub fn raw_parts(name: &str) -> Option<(String, Vec<u8>)> {
    if let Some(dir) = folder() {
        let (meta_path, arr_path) = (dir.join(format!("{name}.json")), dir.join(format!("{name}.npz")));
        if meta_path.exists() && arr_path.exists() {
            match (std::fs::read_to_string(&meta_path), std::fs::read(&arr_path)) {
                (Ok(t), Ok(b)) => return Some((t, b)),
                (Err(e), _) | (_, Err(e)) => log::warn!("{name}: {e}"),
            }
        }
    }
    embedded(name).map(|(t, b)| (t.to_string(), b.to_vec()))
}

static CACHE: Lazy<Mutex<HashMap<String, Option<Arc<LiveModel>>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// The model `name`, loaded once (None when it is not there or does not load; the error is logged once).
pub fn cached(name: &str) -> Option<Arc<LiveModel>> {
    let mut cache = CACHE.lock();
    if let Some(m) = cache.get(name) {
        return m.clone();
    }
    let got = match load(name, None) {
        Ok(m) => m.map(Arc::new),
        Err(err) => {
            log::warn!("live model {name} not loaded: {err}");
            None
        }
    };
    cache.insert(name.to_string(), got.clone());
    got
}
