#!/usr/bin/env bash
# Option Desk: every job that needs the laptop, in one run, with no Claude needed.
#
# Run it from your stock_market_sim folder (your own checkout is not touched; the run uses a separate folder):
#
#   git fetch origin laptop/run-all && bash <(git show FETCH_HEAD:laptop_all.sh)
#
# The index family alone, from its own branch, with no deploy:
#
#   git fetch origin feature/one-index-model && OPTIONDESK_BRANCH=feature/one-index-model bash <(git show FETCH_HEAD:laptop_all.sh) --jobs indexfamily
#
# What it does, in order (each job is logged, timed and listed in the summary):
#   setup     fetch branch laptop/run-all into a separate worktree (../stock_market_sim_laptop_run), link your
#             python/data folder into it, pick or make a Python environment and install only what is missing
#   pytests   python -m pytest tests
#   chart     tools/fetch_chart_data.py all (Yahoo + NSE), then tools/run_chart_model.py on the full data
#             (the report goes to python/reports/chart_model, the trained weights to laptop_results/chart_weights)
#   multiday  tools/run_multiday_tune.py live (only if needed) + export, then the strategy reviewer on its trades
#   btst      tools/run_btst_v2_lab.py simulate/fit/report with the 15:27 exit fix, the BTST v2 report page,
#             the reviewer, then tools/btst_v2_rework.py on the new report
#   newindices  tools/build_new_indices.py for Sensex, Fin Nifty, Midcap Select and Next 50: the shipped Kite daily
#             history, the Kite minute bars (branch data/new-index-minutes) into the minute store, NSE option chains,
#             their models in optionselling/trained/<key>/, the reviewer on each ranker, then the intraday, BTST and
#             multi-day labs and the four profiles with the reviewer on each (hours per index; not Sensex's labs:
#             its chains are on BSE; Next 50 gets no reviewer or labs, it is left out of trading). Summary: reports/new_indices/summary.md; model files copied to laptop_results
#   indexfamily  only when asked for by name: Sensex option history from BSE's daily files with its models and labs
#             (hours), then tools/run_index_family.py on the real chains of the five indices that are traded (minutes; Next
#             50 is left out of trading). Trains and tests only. Summary: reports/index_family/summary.md
#   rust      cargo test --workspace (only when cargo is installed)
#   deploy    only when the tests above passed in this run: branch release/monday-dec21 to your Oracle server with
#             deploy/deploy_oracle.sh, using this laptop's own ssh keys. The server (user@address or an ssh alias)
#             comes from DEPLOY_HOST, else ~/.config/optionselling/deploy/oracle_host, else it asks once at the start
#             and saves it there. The address never goes into the logs or the results.
#   results   commit the summary, the log, the reports, the weights and the chart data (compressed) to a new branch
#             laptop-results/<date-time> and push it; if the push fails, one .tar.gz in your home folder to upload
#
# A failed job is written down and the next job still runs; a setup problem stops the run with a plain message.
# Options:  --jobs pytests,chart,multiday,btst,newindices,rust,deploy   (default: all)
#           --no-deploy      everything but the deploy
#           --no-push        keep the results local (the .tar.gz is still made)
#           --dry-run        do the setup, print each job's commands, run none of them
#           --quick          tiny chart model run (1 seed, 1 epoch) to check the pipeline end to end
# Environment: CHART_DIR (default ~/Downloads/optionselling_training_data/chart), CHART_WHAT (default all),
#              MULTIDAY_SEEDS=1 (refit the ten networks on export), OPTIONDESK_BRANCH (default laptop/run-all),
#              DEPLOY_BRANCH (default release/monday-dec21), DEPLOY_HOST, SSH_OPTS (passed to the deploy script),
#              OPTIONDESK_DATA (the data folder to link in, default <your clone>/python/data).
# Windows (Git Bash) works too: the data folder is linked with a directory junction (no admin rights needed).

set -uo pipefail

BRANCH="${OPTIONDESK_BRANCH:-laptop/run-all}"
JOBS="pytests,chart,multiday,btst,newindices,rust,deploy"
DEPLOY_BRANCH="${DEPLOY_BRANCH:-release/monday-dec21}"
HOST_FILE="$HOME/.config/optionselling/deploy/oracle_host"
PUSH=1
DRY=0
QUICK=0
CHART_DIR="${CHART_DIR:-$HOME/Downloads/optionselling_training_data/chart}"
CHART_WHAT="${CHART_WHAT:-all}"
STAMP="$(date +%Y%m%d-%H%M%S)"

while [ $# -gt 0 ]; do
    case "$1" in
        --jobs) JOBS="$2"; shift 2 ;;
        --jobs=*) JOBS="${1#*=}"; shift ;;
        --no-push) PUSH=0; shift ;;
        --no-deploy) JOBS="$(sed -E 's/(^|,)deploy(,|$)/\1\2/; s/,,/,/; s/^,|,$//g' <<< "$JOBS")"; shift ;;
        --dry-run) DRY=1; shift ;;
        --quick) QUICK=1; shift ;;
        -h|--help) sed -n '2,40p' "${BASH_SOURCE[0]}" 2>/dev/null || true; exit 0 ;;
        *) echo "Unknown option: $1 (try --help)"; exit 2 ;;
    esac
done

LOG="${TMPDIR:-/tmp}/optiondesk_laptop_run_$STAMP.log"
exec > >(tee -a "$LOG") 2>&1

say()  { printf '\n==> %s\n' "$*"; }
die()  { printf '\nSTOPPED: %s\nFull log: %s\n' "$*" "$LOG"; exit 2; }
want() { case ",$JOBS," in *",$1,"*) return 0 ;; *) return 1 ;; esac; }

WIN=0; case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) WIN=1 ;; esac
# link_dir SRC DST: a symlink; on Windows a directory junction (Git Bash's ln -s copies the folder instead)
link_dir() {
    if [ "$WIN" = 1 ]; then MSYS_NO_PATHCONV=1 cmd /c mklink /J "$(cygpath -w "$2")" "$(cygpath -w "$1")" >/dev/null
    else ln -s "$1" "$2"; fi
}
TAR=(tar); [ "$WIN" = 1 ] && TAR=(tar --force-local)   # else tar reads C:/... as a remote host
# venv_py DIR: the python inside a virtual environment (bin/ on Linux and macOS, Scripts/ on Windows)
venv_py() { local p; for p in "$1/bin/python" "$1/Scripts/python.exe"; do [ -x "$p" ] && { echo "$p"; return 0; }; done; return 1; }

declare -a SUMMARY=()
FAILED=0
note() { SUMMARY+=("$1"); }   # one line per job for the summary

# run NAME CMD...: runs a command in the current folder, logs it, returns its exit code
run() {
    local name="$1"; shift
    printf '\n--- [%s] %s\n' "$name" "$*"
    if [ "$DRY" = 1 ]; then echo "(dry run: not run)"; return 0; fi
    local t0=$SECONDS
    "$@"; local rc=$?
    printf -- '--- [%s] exit %s after %ss\n' "$name" "$rc" "$((SECONDS - t0))"
    return $rc
}

# review NAME REPORT_MD CMD...: the strategy reviewer exits 1 when its verdict is "fail"; that is a result, not an
# error, as long as it wrote its report during this run
review() {
    local name="$1" md="$2"; shift 2
    local mark; mark="$(mktemp)"
    run "$name" "$@" >&2; local rc=$?
    if [ "$rc" = 0 ]; then rm -f "$mark"; echo pass; return 0; fi
    if [ "$rc" = 1 ] && [ -f "$md" ] && [ "$md" -nt "$mark" ]; then rm -f "$mark"; echo fail-verdict; return 0; fi
    rm -f "$mark"; echo error; return 1
}

say "Option Desk laptop run $STAMP (log: $LOG)"
echo "jobs: $JOBS   branch: $BRANCH   push: $PUSH   dry run: $DRY   quick: $QUICK"

# ---------------------------------------------------------------- setup: repo and worktree
say "Setup: repository"
command -v git >/dev/null || die "git is not installed."
MAIN="$(git rev-parse --show-toplevel 2>/dev/null || true)"
if [ -z "$MAIN" ] || ! grep -q "stock_market_sim" <<< "$(git -C "$MAIN" remote get-url origin 2>/dev/null)"; then
    if [ -d "$HOME/stock_market_sim/.git" ]; then
        MAIN="$HOME/stock_market_sim"
    else
        die "Run this from your stock_market_sim folder (cd into it first)."
    fi
fi
# a worktree's own top level is not the main clone: use the clone that owns the .git folder
COMMON="$(git -C "$MAIN" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$MAIN/.git")"
MAIN="$(dirname "$COMMON")"
echo "your clone: $MAIN"
WT="$(dirname "$MAIN")/stock_market_sim_laptop_run"

git -C "$MAIN" fetch origin "$BRANCH" || die "Could not fetch $BRANCH from GitHub. Check the internet and that 'git fetch' works in $MAIN, then run the command again."
TARGET="$(git -C "$MAIN" rev-parse FETCH_HEAD)"
echo "branch $BRANCH is at $TARGET"

if [ -e "$WT" ]; then
    [ -L "$WT/python/data" ] && rm -f "$WT/python/data"   # never follow the link into your data
    git -C "$MAIN" worktree remove --force "$WT" 2>/dev/null || rm -rf "$WT"
fi
git -C "$MAIN" worktree prune
git -C "$MAIN" worktree add --force --detach "$WT" "$TARGET" >/dev/null || die "Could not make the run folder $WT."
echo "run folder: $WT"

DATA_SRC="${OPTIONDESK_DATA:-$MAIN/python/data}"
mkdir -p "$DATA_SRC"
link_dir "$DATA_SRC" "$WT/python/data" || die "Could not link $DATA_SRC into the run folder."
echo "data folder: $DATA_SRC"
RES="$WT/laptop_results"

# ---------------------------------------------------------------- setup: deploy target (asked now, used last)
DHOST=""
if want deploy; then
    say "Setup: deploy target"
    DHOST="${DEPLOY_HOST:-}"
    [ -z "$DHOST" ] && [ -s "$HOST_FILE" ] && DHOST="$(head -1 "$HOST_FILE" | tr -d '[:space:]')"
    if [ -z "$DHOST" ] && [ "$DRY" = 0 ] && { exec 3</dev/tty; } 2>/dev/null; then
        printf 'Oracle server for the deploy (user@address or your ssh alias; Enter = no deploy this run): '
        read -r DHOST <&3 || DHOST=""
        exec 3<&-
        DHOST="$(tr -d '[:space:]' <<< "$DHOST")"
        if [ -n "$DHOST" ]; then mkdir -p "$(dirname "$HOST_FILE")" && printf '%s\n' "$DHOST" > "$HOST_FILE" && chmod 600 "$HOST_FILE"; fi
    fi
    if [ -z "$DHOST" ]; then
        echo "no deploy target: the deploy will be skipped"
    elif [ "$DRY" = 0 ]; then
        # shellcheck disable=SC2086
        if ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$DHOST" true 2>/dev/null; then
            echo "ssh to the server works (address kept out of the logs)"
        else
            echo "ssh to the server failed now (BatchMode, keys only): the deploy will be skipped unless it works by then"
        fi
    fi
fi
mkdir -p "$RES"

# ---------------------------------------------------------------- setup: Python
say "Setup: Python"
NEED_MODS="numpy pandas pyarrow scipy pytest"
want chart && NEED_MODS="$NEED_MODS lightgbm torch"
{ want multiday || want btst; } && NEED_MODS="$NEED_MODS lightgbm torch sklearn"
{ want newindices || want indexfamily; } && NEED_MODS="$NEED_MODS lightgbm torch sklearn"
missing() { local py="$1" m out=""; for m in $NEED_MODS; do "$py" -c "import $m" 2>/dev/null || out="$out $m"; done; echo "$out"; }

PY=""
if [ -n "${VIRTUAL_ENV:-}" ] && venv_py "$VIRTUAL_ENV" >/dev/null; then PY="$(venv_py "$VIRTUAL_ENV")"
elif venv_py "$MAIN/python/.venv" >/dev/null; then PY="$(venv_py "$MAIN/python/.venv")"
elif venv_py "$MAIN/.venv" >/dev/null; then PY="$(venv_py "$MAIN/.venv")"
fi
# the system Python: python3, or python where python3 is missing or only the Windows Store stub
SYSPY=""
for c in python3 python; do command -v "$c" >/dev/null && "$c" --version >/dev/null 2>&1 && { SYSPY="$(command -v "$c")"; break; }; done
if [ -z "$PY" ]; then
    [ -n "$SYSPY" ] || die "python3 is not installed."
    if [ -z "$(missing "$SYSPY")" ]; then
        PY="$SYSPY"
    else
        echo "making $MAIN/python/.venv (it can still use the packages $SYSPY already has)"
        "$SYSPY" -m venv --system-site-packages "$MAIN/python/.venv" || die "Could not make a Python environment (on Ubuntu: sudo apt install python3-venv)."
        PY="$(venv_py "$MAIN/python/.venv")"
    fi
fi
echo "python: $PY ($("$PY" --version 2>&1))"
MISS="$(missing "$PY")"
if [ -n "$MISS" ]; then
    if [ "$PY" = "$SYSPY" ] && [ -z "${VIRTUAL_ENV:-}" ]; then
        die "Your python3 lacks:$MISS. Make python/.venv or activate your own environment, then run again."
    fi
    echo "installing into this environment:$MISS"
    pips=""
    for m in $MISS; do
        case "$m" in
            torch) ;;
            sklearn) pips="$pips scikit-learn" ;;
            *) pips="$pips $m" ;;
        esac
    done
    if [ -n "$pips" ]; then
        # shellcheck disable=SC2086
        "$PY" -m pip install --quiet $pips || die "Could not install:$pips (see the log above)."
    fi
    case " $MISS " in *" torch "*)
        # the CPU build is about a tenth of the size of the default one
        "$PY" -m pip install --quiet torch --index-url https://download.pytorch.org/whl/cpu \
            || "$PY" -m pip install --quiet torch || die "Could not install torch (see the log above)." ;;
    esac
    MISS="$(missing "$PY")"
    [ -z "$MISS" ] || die "Still missing after install:$MISS."
fi
"$PY" -m pip freeze > "$RES/pip_freeze.txt" 2>/dev/null || true

cd "$WT/python" || die "Run folder is missing its python folder."

# ---------------------------------------------------------------- jobs
PY_OK=0
RUST_OK=0   # 1 passed, 2 cargo not installed
if want pytests; then
    say "Job: Python tests"
    if run pytests "$PY" -m pytest -q tests; then note "pytests: passed"; PY_OK=1; else note "pytests: FAILED (see log)"; FAILED=1; fi
fi

if want chart; then
    say "Job: chart data pull and chart model"
    CARGS=()
    [ "$QUICK" = 1 ] && CARGS=(--seeds 1 --scratch-seeds 1 --shuffles 1 --epochs 1)
    if run chart-data "$PY" tools/fetch_chart_data.py "$CHART_WHAT" --out "$CHART_DIR"; then
        rows="$( [ -f "$CHART_DIR/markets.csv" ] && echo $(( $(wc -l < "$CHART_DIR/markets.csv") - 1 )) || echo 0 )"
        mkdir -p "$RES/chart_weights"
        if run chart-model "$PY" tools/run_chart_model.py --data "$CHART_DIR" --export "$RES/chart_weights" "${CARGS[@]}"; then
            note "chart: data pulled ($rows markets), model run done (reports/chart_model, weights saved)"
        else
            note "chart: data pulled ($rows markets), model run FAILED (see log)"; FAILED=1
        fi
        if [ "$DRY" = 0 ] && [ -d "$CHART_DIR" ]; then
            # the data the cloud retrains on; the raw downloads stay on the laptop
            "${TAR[@]}" -C "$(dirname "$CHART_DIR")" --exclude="$(basename "$CHART_DIR")/raw" -czf "$RES/chart_data.tar.gz" "$(basename "$CHART_DIR")" \
                && echo "chart data packed: $(du -h "$RES/chart_data.tar.gz" | cut -f1)"
            if [ -f "$RES/chart_data.tar.gz" ] && [ "$(stat -c %s "$RES/chart_data.tar.gz")" -gt 94000000 ]; then
                split -b 90m -d "$RES/chart_data.tar.gz" "$RES/chart_data.tar.gz.part" && rm -f "$RES/chart_data.tar.gz"
                echo "split into 90 MB parts (GitHub takes files up to 100 MB)"
            fi
        fi
    else
        note "chart: data pull FAILED, model not run (see log)"; FAILED=1
    fi
fi

if want multiday; then
    say "Job: multi-day v2 trades for the reviewer"
    MD=data/lab/multiday
    if [ ! -f "$MD/predicted_v2.parquet" ] && [ ! -f "$MD/live_exits.parquet" ] && [ "$DRY" = 0 ]; then
        note "multiday: skipped (no $MD/live_exits.parquet or predicted_v2.parquet on this laptop)"
    else
        ok=1
        if [ ! -f "$MD/predicted_v2.parquet" ]; then run multiday-live "$PY" tools/run_multiday_tune.py live || ok=0; fi
        EXP=(export); [ "${MULTIDAY_SEEDS:-0}" = 1 ] && EXP+=(--seeds)
        [ "$ok" = 1 ] && { run multiday-export "$PY" tools/run_multiday_tune.py "${EXP[@]}" || ok=0; }
        if [ "$ok" = 1 ]; then
            v="$(review multiday-review reports/reviews/multiday_v2.md "$PY" tools/review_result.py multiday-v2 --trades "$MD/review_trades.json" | tail -1)"
            [ -f "$MD/review_trades.json" ] && cp "$MD/review_trades.json" "$RES/multiday_review_trades.json"
            if [ "$v" = error ]; then note "multiday: trades exported, reviewer FAILED to run"; FAILED=1
            else note "multiday: trades exported, reviewer verdict: $v"; fi
        else
            note "multiday: FAILED (see log)"; FAILED=1
        fi
    fi
fi

if want btst; then
    say "Job: BTST v2 lab rerun with the 15:27 exit fix"
    if [ ! -f data/model/inputs_full.parquet ] && [ "$DRY" = 0 ]; then
        note "btst: skipped (no data/model/inputs_full.parquet on this laptop)"
    else
        ok=1
        for stage in simulate fit report; do
            run "btst-$stage" "$PY" tools/run_btst_v2_lab.py "$stage" || { ok=0; note "btst: lab stage '$stage' FAILED (see log)"; break; }
        done
        if [ "$ok" = 1 ]; then
            run btst-page "$PY" tools/btst_v2_report.py || { ok=0; note "btst: report page FAILED (see log)"; }
        fi
        if [ "$ok" = 1 ]; then
            v1="$(review btst-review reports/reviews/btst_v2.md "$PY" tools/review_result.py btst-v2 | tail -1)"
            v2="$(review btst-rework reports/reviews/btst_v2_rework.md "$PY" tools/btst_v2_rework.py | tail -1)"
            note "btst: lab rerun done; reviewer verdict: $v1; rework verdict: $v2"
            { [ "$v1" = error ] || [ "$v2" = error ]; } && FAILED=1
        else
            FAILED=1
        fi
        [ -f data/lab/btst_v2/report.json ] && cp data/lab/btst_v2/report.json "$RES/btst_v2_lab_report.json"
    fi
fi

if want newindices; then
    say "Job: history, models and the reviewer for Sensex, Fin Nifty, Midcap Select and Next 50"
    NI_ARGS=(--chart-dir "$CHART_DIR")
    [ "$QUICK" = 1 ] && NI_ARGS+=(--keys finnifty --jobs daily,minutes,chains,train,review)
    if run newindices "$PY" tools/build_new_indices.py "${NI_ARGS[@]}"; then
        mkdir -p "$RES/new_indices"
        for k in sensex finnifty midcpnifty niftynxt50; do
            [ -d "optionselling/trained/$k" ] && cp -r "optionselling/trained/$k" "$RES/new_indices/"
        done
        if [ -f reports/new_indices/summary.json ]; then
            # one line per index: its reviewer verdict, or why it has none
            v="$("$PY" -c 'import json,sys; d=json.load(open(sys.argv[1])); print("; ".join(k+": "+(r.get("review",{}).get("verdict") or "no verdict") for k,r in d.items()))' reports/new_indices/summary.json 2>/dev/null)"
            note "newindices: done (reports/new_indices/summary.md); reviewer: ${v:-see the summary}"
        else
            note "newindices: done, but no summary was written (see log)"
        fi
    else
        note "newindices: FAILED (see log)"; FAILED=1
    fi
fi

if want indexfamily; then
    say "Job: Sensex chains from BSE, then one model for the five traded indices on the real chains"
    if run sensex-chains "$PY" tools/build_new_indices.py --keys sensex --chart-dir "$CHART_DIR" $([ "$QUICK" = 1 ] && echo --jobs daily,minutes,chains); then
        mkdir -p "$RES/new_indices"; cp -r optionselling/trained/sensex "$RES/new_indices/" 2>/dev/null
        [ -f reports/new_indices/summary.md ] && cp reports/new_indices/summary.md "$RES/sensex_summary.md"
        note "indexfamily: Sensex: $(grep -m1 'Option chains' reports/new_indices/summary.md 2>/dev/null || echo 'see the log')"
    else
        note "indexfamily: the Sensex build FAILED (see log)"; FAILED=1
    fi
    git -C "$WT" checkout -q -- python/reports/new_indices 2>/dev/null   # that report covers Sensex only: keep the 21 Dec one
    FAM_ARGS=(all); [ "$QUICK" = 1 ] && FAM_ARGS+=(--quick)
    if run index-family "$PY" tools/run_index_family.py "${FAM_ARGS[@]}"; then
        note "indexfamily: done (reports/index_family/summary.md)"
    else
        note "indexfamily: FAILED (see log)"; FAILED=1
    fi
fi

if want rust; then
    say "Job: Rust tests"
    if command -v cargo >/dev/null; then
        (cd "$WT/rust" && run rust cargo test --workspace --no-fail-fast) > "$RES/rust_tests.txt" 2>&1; rc=$?
        tail -5 "$RES/rust_tests.txt"
        passed=$(grep -o '[0-9]* passed' "$RES/rust_tests.txt" | awk '{s+=$1} END {print s+0}')
        failed=$(grep -o '[0-9]* failed' "$RES/rust_tests.txt" | awk '{s+=$1} END {print s+0}')
        if [ "$rc" = 0 ]; then note "rust: $passed passed"; RUST_OK=1; else note "rust: $passed passed, $failed FAILED (laptop_results/rust_tests.txt)"; FAILED=1; fi
    else
        note "rust: skipped (cargo not installed)"; RUST_OK=2
    fi
fi

if want deploy; then
    say "Job: deploy $DEPLOY_BRANCH to the Oracle server"
    if [ -z "$DHOST" ]; then
        note "deploy: skipped (no server given)"
    elif [ "$PY_OK" != 1 ] || { want rust && [ "$RUST_OK" = 0 ]; } || ! want rust; then
        note "deploy: NOT RUN, the tests did not all pass in this run (deploy needs the pytests and rust jobs to pass)"
        FAILED=1
    elif [ "$DRY" = 1 ]; then
        echo "(dry run: would deploy $DEPLOY_BRANCH with deploy/deploy_oracle.sh)"; note "deploy: dry run, not run"
    else
        DWT="$(dirname "$MAIN")/stock_market_sim_deploy"
        if git -C "$MAIN" fetch origin "$DEPLOY_BRANCH"; then
            DTARGET="$(git -C "$MAIN" rev-parse FETCH_HEAD)"
            [ -e "$DWT" ] && { git -C "$MAIN" worktree remove --force "$DWT" 2>/dev/null || rm -rf "$DWT"; }
            git -C "$MAIN" worktree prune
            git -C "$MAIN" worktree add --force --detach "$DWT" "$DTARGET" >/dev/null
            echo
            echo "################################################################"
            echo "#  DEPLOYING $DEPLOY_BRANCH ($DTARGET) TO THE LIVE SERVER NOW"
            echo "################################################################"
            [ "$RUST_OK" = 2 ] && echo "(Rust tests were not run on this laptop: cargo is missing; they passed in the cloud)"
            t0=$SECONDS
            (cd "$DWT" && bash deploy/deploy_oracle.sh "$DHOST") > "$RES/deploy.txt" 2>&1; rc=$?
            # the server address stays out of the results
            hostpart="${DHOST#*@}"
            sed -i -e "s|$(printf '%s' "$DHOST" | sed 's/[.[\*^$|]/\\&/g')|<server>|g" \
                   -e "s|$(printf '%s' "$hostpart" | sed 's/[.[\*^$|]/\\&/g')|<server>|g" "$RES/deploy.txt"
            cat "$RES/deploy.txt"
            if [ "$rc" = 0 ]; then
                note "deploy: DONE, $DEPLOY_BRANCH ${DTARGET:0:7} is live after $((SECONDS - t0))s (laptop_results/deploy.txt)"
            else
                note "deploy: FAILED with exit $rc (laptop_results/deploy.txt); the script backs up the old binary first"
                FAILED=1
            fi
        else
            note "deploy: FAILED, could not fetch $DEPLOY_BRANCH"; FAILED=1
        fi
    fi
fi

# ---------------------------------------------------------------- results
say "Results"
{
    echo "# Laptop run $STAMP"
    echo
    echo "- branch: $BRANCH at $TARGET"
    echo "- machine: $(uname -sr), python $("$PY" --version 2>&1 | cut -d' ' -f2)"
    echo "- jobs asked: $JOBS (dry run: $DRY, quick: $QUICK)"
    echo
    for s in "${SUMMARY[@]}"; do echo "- $s"; done
} > "$RES/summary.md"
cat "$RES/summary.md"
cp "$LOG" "$RES/run.log" 2>/dev/null || true
if [ -n "$DHOST" ] && [ -f "$RES/run.log" ]; then
    sed -i -e "s|$(printf '%s' "$DHOST" | sed 's/[.[\*^$|]/\\&/g')|<server>|g" \
           -e "s|$(printf '%s' "${DHOST#*@}" | sed 's/[.[\*^$|]/\\&/g')|<server>|g" "$RES/run.log"
fi

cd "$WT" || die "Run folder vanished."
rm -f python/data   # the link, never the data
git add -A laptop_results python/reports >/dev/null 2>&1
ID=()   # your own git name and email when set, else a plain stand-in
git config user.name >/dev/null || ID+=(-c "user.name=Option Desk laptop run")
git config user.email >/dev/null || ID+=(-c "user.email=laptop-run@localhost")
git "${ID[@]}" commit -q -m "Laptop run $STAMP: results" || echo "(nothing new to commit)"
link_dir "$DATA_SRC" python/data 2>/dev/null || true

OUTBR="laptop-results/$STAMP"
PUSHED=0
if [ "$PUSH" = 1 ] && [ "$DRY" = 0 ]; then
    if git -c push.negotiate=true push origin "HEAD:refs/heads/$OUTBR"; then PUSHED=1; fi
fi
if [ "$PUSHED" = 1 ]; then
    echo
    echo "RESULTS PUSHED to branch $OUTBR"
else
    TGZ="$HOME/optiondesk_results_$STAMP.tar.gz"
    "${TAR[@]}" -C "$WT" -czf "$TGZ" laptop_results python/reports && echo && echo "RESULTS FILE: $TGZ ($(du -h "$TGZ" | cut -f1))"
    [ "$PUSH" = 1 ] && [ "$DRY" = 0 ] && echo "The push failed: upload that file in the chat instead."
fi

echo
sed -n '7,$p' "$RES/summary.md"
if [ "$FAILED" = 1 ]; then
    echo; echo "DONE WITH PROBLEMS: some jobs failed (listed above). Results were still saved. Log: $LOG"; exit 1
fi
echo; echo "DONE: every job finished. Log: $LOG"
exit 0
