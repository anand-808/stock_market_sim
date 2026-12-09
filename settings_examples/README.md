# Settings examples

These files show the shape of the private settings, with every value left empty. Never put real
values here, and never copy filled-in files into the project folder.

The real files live outside the project, in `~/.config/optionselling/` (or the folder in
`OPTIONSELLING_SECRETS_DIR`), readable by you only. The desk and the CLI write them for you:

| Example | Real file | Written by |
|---|---|---|
| `brokers/desk.broker.json` | `~/.config/optionselling/brokers/desk.broker.json` | desk, Live market tab, Save & Connect (INDstocks) |
| `brokers/desk.groww.json` | `~/.config/optionselling/brokers/desk.groww.json` | desk, Groww tab, Save & Connect |
| `telegram.json` | `~/.config/optionselling/telegram.json` | `python -m optionselling.cli telegram-setup` |
| `deploy/deploy.env` | `~/.config/optionselling/deploy/deploy.env` | `./deploy_phone.sh` |
| (none) | `~/.config/optionselling/deploy/relay_key` | `./deploy_phone.sh` |
| (none) | `~/.config/optionselling/desk_login.json` | `python -m optionselling.cli set-login` |

The broker file is named after the desk's database: `--db data/paper.db` uses `brokers/paper.broker.json`.

If a key or token ever lands in a file that is shared, pasted, synced or committed, rotate it at once.
