//! The order gateway's calls: the basket preview with a holding time, and the verdict on the levels it shows.
mod common;

use common::*;
use serde_json::json;

#[test]
fn the_gateway_gets_levels_for_the_hold_and_a_verdict_on_them() {
    let dir = TmpDir::new("order-levels");
    let d = desk(&dir, 7);
    let v = post_view(&d, json!({"source": {"mode": "synthetic", "action": "none"}}));
    let row = v["chain"].as_array().unwrap().iter().min_by(|a, b| {
        let off = |r: &serde_json::Value| (f(&r["strike"]) - f(&v["spot"])).abs();
        off(a).total_cmp(&off(b))
    }).unwrap();
    let cell = &row["upper"];
    for side in ["direct", "inverse"] {
        let leg = json!({"kind": "U", "side": side, "strike": row["strike"], "expiry": v["expiry"], "units": 1, "entry": cell["value"], "entry_iv": cell["iv"]});
        let preview = |holding: serde_json::Value| post(&d, "/data/simlab", &json!({"action": "preview_basket", "legs": [leg], "holding": holding}));
        let old = preview(json!(null));
        assert!(old.get("levels").is_none(), "{old}");
        let (day, swing) = (preview(json!("intraday")), preview(json!("swing")));
        assert_eq!(day["levels"]["holding"], "intraday", "{day}");
        assert_eq!(day["levels"]["sl_gd"], day["sl_gd"]);
        assert!(f(&day["sl_gd"]) < 0.0 && f(&day["target_gd"]) > 0.0 && f(&swing["sl_gd"]) < f(&day["sl_gd"]), "{day} {swing}");
        assert!(f(&day["levels"]["swing_points"]) > 10.0);
        if side == "direct" {
            assert!(f(&day["sl_gd"]) > f(&day["max_loss"]), "the SL of a bought option is not its whole premium: {day}");
        }
        assert_eq!((&day["max_profit"], &day["max_loss"], &day["margin_required"]), (&old["max_profit"], &old["max_loss"], &old["margin_required"]));

        let judge = |sl: f64| {
            let out = post_view(&d, json!({"source": {"mode": "synthetic", "action": "none"}, "strategy_expiry": v["expiry"],
                "custom": {"legs": [{"kind": "U", "side": side, "strike": row["strike"], "units": 1, "entry": cell["value"]}],
                           "exit": {"sl_multiple": 0.5, "target_fraction": 0.5, "time_exit_minutes": 30}},
                "evaluate": {"key": "custom", "holding": "intraday", "levels": {"sl_gd": sl, "target_gd": day["target_gd"]}}}));
            assert!(out["evaluation"]["numbers"].is_object(), "{}", out["evaluation"]);
            f(&out["evaluation"]["numbers"]["prob_sl"])
        };
        assert!(judge(0.5 * f(&day["sl_gd"])) > judge(4.0 * f(&day["sl_gd"])), "{side}");
    }
}
