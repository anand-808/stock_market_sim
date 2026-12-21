# Shared settings of the engine split (sourced by the other scripts). Server 1 = the main desk, server 2 = engines.
S1_PRIVATE="${S1_PRIVATE:-10.0.0.165}"
S2_PRIVATE="${S2_PRIVATE:-10.0.0.244}"
# index key, fixed port on server 2 (app::indices::remote_port), risk snapshot name (portfolio_risk)
ENGINES="banknifty:8771:bank_nifty finnifty:8772:fin_nifty midcpnifty:8773:midcap_select niftynxt50:8774:next_50 sensex:8775:sensex"
# what the Nifty desk passed its engines (OPTIONSELLING_INDICES), Bank Nifty first
ENGINE_INDICES="banknifty,sensex,finnifty,midcpnifty,niftynxt50"
S2_ROOT="${S2_ROOT:-/opt/engines}"          # server 2: binary, models, data, settings
S1_ROOT="${S1_ROOT:-/opt/optionselling}"    # server 1: the desk as it is
S1_KEY_FILE="$S1_ROOT/.config/optionselling/engines.key"
S2_KEY_FILE="$S2_ROOT/.config/optionselling/engines.key"
SYNC_SSH_KEY=/root/.ssh/engines_sync        # server 1 root's key; server 2 lets it run sync_recv.sh only
DROPIN=/etc/systemd/system/optionselling-desk.service.d/70-engines-server2.conf
