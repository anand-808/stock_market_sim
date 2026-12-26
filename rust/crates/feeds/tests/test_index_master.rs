//! The INDstocks index list names some indices its own way ("Nifty Financial", "Nifty Midcap Sel"): each desk must
//! find its index there, and a desk that cannot must say so instead of asking for an option chain with no index.
mod common;

use common::*;
use dcore::underlyings::{Underlying, FINNIFTY, MIDCPNIFTY, NIFTY, NIFTYNXT50};
use feeds::feeds::*;

/// The rows of the 21 Dec 2026 index list around these indices (columns as INDstocks sends them).
const INDEX_CSV: &str = "EXCH,SEGMENT,SECURITY_ID
BSE,SENSEX,40000006
NSE,Nifty Midcap 50,40000017
NSE,Nifty Next 50,40000040
NSE,Nifty Midcap 100,40000056
BSE,S&P BSE MidCap Select,40000068
BSE,S&P BSE Fin. Ser,40000080
NSE,Nifty Midcap Sel,40000093
NSE,Nifty Financial,40000100
NSE,Nifty Midcap Liquid 15,40000109
";

fn feed(dir: &TempDir, u: &Underlying, names: Vec<String>) -> IndstocksFeed {
    let now = at(d(2026, 12, 21), 9, 10, 0);
    for (source, text) in [("index", INDEX_CSV), ("equity", ""), ("fno", "")] {
        std::fs::write(dir.path().join(format!("indstocks_{source}_2026-12-21.csv")), text).unwrap();
    }
    IndstocksFeed::new(IndstocksOptions {
        token: Some("t".into()),
        token_set_at: Some(now),
        underlying: u.fo_symbol.into(),
        underlying_id: String::new(),
        exchange: u.exchange.into(),
        master_symbols: names,
        cache_dir: dir.path().to_path_buf(),
        cfg: cfg(),
        auto_stream: false,
        clock: Some(std::sync::Arc::new(move || now)),
        sleep: Some(std::sync::Arc::new(|_| {})),
        ..IndstocksOptions::default()
    })
    .unwrap()
}

fn names(u: &Underlying) -> Vec<String> {
    u.master_symbols.iter().map(|s| s.to_string()).collect()
}

#[test]
fn each_index_is_found_under_the_name_indstocks_gives_it() {
    for (u, id) in [(&*FINNIFTY, "40000100"), (&*MIDCPNIFTY, "40000093"), (&*NIFTYNXT50, "40000040")] {
        let dir = TempDir::new("index-master");
        let f = feed(&dir, u, names(u));
        f.ensure_instruments(None).unwrap();
        assert_eq!(f.underlying_id(), id, "{}", u.label);
    }
}

#[test]
fn an_index_not_in_the_list_is_named_instead_of_asking_for_a_chain_with_no_index() {
    let dir = TempDir::new("index-master");
    let f = feed(&dir, &FINNIFTY, vec!["NIFTY FIN SERVICE".into()]);
    let e = f.fetch_chain(&at(d(2026, 12, 21), 9, 10, 0)).unwrap_err().to_string();
    assert!(e.contains("FINNIFTY index is not in today's INDstocks index list") && e.contains("NIFTY FIN SERVICE"), "{e}");
}

/// Next 50 has no page and no place in the drop-down: the search has to find its options by the name people use.
#[test]
fn next_50_options_are_found_by_search_on_the_nifty_desk() {
    let dir = TempDir::new("index-master");
    let f = feed(&dir, &NIFTY, names(&NIFTY));
    let head = "EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE,LOT_SIZE\n";
    let rows = "NSE,D,51,OPTIDX,2026-12-29,NIFTYNXT50-Dec2026-69000-CE,69000,CE,25\nNSE,D,52,OPTIDX,2026-12-29,NIFTY-Dec2026-26000-CE,26000,CE,65\n";
    std::fs::write(dir.path().join("indstocks_fno_2026-12-21.csv"), format!("{head}{rows}")).unwrap();
    for q in ["next 50 69000 CE", "nifty next 50 69000", "NIFTYNXT50 69000", "niftynxt"] {
        let got = f.search(q, 10).unwrap();
        assert!(got.iter().any(|i| i.id() == "51") && !got.iter().any(|i| i.id() == "52"), "{q}: {} found", got.len());
    }
    assert!(f.search("next 50", 10).unwrap().iter().any(|i| i.id() == "40000040")); // and the index itself
}
