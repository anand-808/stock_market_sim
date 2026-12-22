# One model for the index family

**Next 50 is left out of trading** (decided 22 Dec 2026): most strikes near the money had no buyer or seller. No lab,
reviewer, playbook or algo model runs for it (`NOT_TRADED` in `optionselling/underlyings.py`), so the desk's algos have
nothing to trade with there. Its page, prices and history stay, and its history still trains the move forecast.

`summary.md` compares each index with the 21 Dec run (`dec21.json`, copied from that run's log). Profile 4's choosing
period on 21 Dec was 2021 to 7 Aug 2026, the others' 1 Jan 2025 to 7 Aug 2026. `results.json` has every number.

These numbers use stand-in option prices from each index's option estimator (Sensex: Nifty's), because the option chains
are on the laptop. The estimator was fitted on all years. They compare models with each other; they do not prove a
profit. The bid-ask spreads are one snapshot, 22 Dec 2026 11:14. Nifty and Bank Nifty were decided at the close here,
not at 15:20 (their minute bars are on the laptop).

Real chains, Sensex from BSE's daily files included (trains and tests only, no deploy):

    git fetch origin feature/one-index-model && OPTIONDESK_BRANCH=feature/one-index-model bash <(git show FETCH_HEAD:laptop_all.sh) --jobs indexfamily

## What an index needs to run on paper

* `optionselling/trained/<key>/algo_playbook.json`, from `tools/export_playbook.py` (reads `data/lab/<key>/*.pkl`, laptop
  only). Without it the algos pause at 9:00.
* `optionselling/trained/<key>/algo_models/{intraday,btst,multiday}` for the profile simulators.
* A desk rule for trades held to settlement and for the wider exits: the Rust runner knows neither yet.

## Size (x86-64, desk idle, no broker, 48 s, 22 Dec 2026)

| engine | memory | database | model files |
|---|---|---|---|
| Nifty | 59 MB | 10.7 MB | up to 2.8 MB |
| Bank Nifty | 59 MB | 5 MB | up to 2.8 MB |
| Sensex | 57 MB | 5 MB | up to 2.8 MB |
| Fin Nifty | 50 MB | 5 MB | up to 2.8 MB |
| Midcap Select | 27 MB | 5 MB | up to 2.8 MB |
| Next 50 | 56 MB | 5 MB | up to 2.8 MB |

CPU was 1 to 4 s in total per engine. The new models add 105 KB (trade model) and 35 KB (move forecast), about 17 ms to
score 14 strategies in Python. Under a live feed engines use more: notes of 21 Dec have 134 MB for Bank Nifty and 236 MB
for Midcap Select, so plan the two servers on live figures.
