# Every login saved, told and guarded: laptop guide

Branch `feature/login-guard`. Anand's desk only. Bharat's desk runs the same program without the setting and logs in as before.
No trading code, model or order setting changed. **Real orders stay off.**

## What it does

| What | How |
|---|---|
| Every login and every wrong try | Saved with time, IP, location and its accuracy, device, browser, screen and time zone. Settings > Desk logins shows them all. |
| Telegram | One message for each, whatever is ticked under Notifications. After 10 refused tries in 10 minutes one message says there are more, and the rest are only saved, so a flood can't hold up the desk's trade messages. |
| Location | The browser has to give one, or the desk stays closed. |
| Wrong passwords | 5 from one address block that address for 60 seconds, then twice as long each time, up to a day. 20 in an hour from anywhere let only known devices in until the hour has passed. |
| Who is logged in | Listed in Settings, with a button to log out one device, the others, or all. |
| Authenticator codes | Built and **off**. Settings > Desk logins > Set up, then Switch on. A device is remembered for 30 days. |

A location comes from the visitor's browser, so a skilled attacker can send a false one. It is a record, not a lock.

## Deploy

On a day off, or after 15:45 on a trading day.

```bash
export SSH_OPTS="-i <key>" S1=ubuntu@<server 1> S2=ubuntu@<server 2>
curl -sI https://option-desk.duckdns.org/login | grep -i permissions-policy     # before: note what it says about geolocation
ENGINES_HOST=$S2 bash deploy/deploy_oracle.sh $S1                                # server 2 first, then server 1
```

The script adds one setting to Anand's desk (`80-login-guard.conf`). If Caddy forbids the location (`geolocation=()`), it
changes that to `geolocation=(self)`, checks the file and keeps a backup. Go on only after `SERVER 2 DONE`, `SERVER DONE` and
`DEPLOY OK`. Restart Bharat's desk after Anand's checks out. Server 2 takes about 6 minutes to settle.

The restart logs everyone out, as every deploy does. Anand's next login asks for the location.

## Check

- The same open trades before and after on every desk; real orders off.
- `curl -s https://option-desk.duckdns.org/auth/status` has `"guard": true`. Bharat's desk, asked on its own port on the
  server, has no `guard`.
- Bharat's service has no `OPTIONSELLING_LOGIN_GUARD` in `systemctl show <service> -p Environment`.
- `systemctl is-active optionselling-preview`: if it runs, tell Anand. It opens with a copy of his login and sends no alerts.
- After Anand's first login: Settings > Desk logins shows his real IP, not 127.0.0.1 or a 10.x address.

## If he can't get in

On server 1:

```bash
sudo <the desk's program> login-pass --db <the desk's database>                # the deploy prints this line filled in
```

For 15 minutes one login needs only the password: no location, no code, no block. With `--codes-off` that login also switches the
authenticator codes off (a lost phone). No restart is needed.

## Files

Beside the database, readable by the desk alone: `desk.logins.jsonl` (the history: up to 5,000 logins and 2,000 refused tries),
`desk.login_devices.json`. The authenticator's secret is in `.config/optionselling/login_codes/`. None of them is sent to server 2.

The one guest login (Settings > Guest account, since Dec 30 2026) is `login_codes/<database>.guest.json`: its name, the hash of its
password and whether it is on. Nothing is written down about a guest's logins. `RELEASE_DEC30.md` says how to switch it off.

## Undo

The two "to roll back later" lines of the deploy. To switch only this off:
`sudo rm /etc/systemd/system/optionselling-desk.service.d/80-login-guard.conf && sudo systemctl daemon-reload && sudo systemctl restart optionselling-desk`
