# The desk on a free cloud server

The desk runs on one cloud server. The laptop and the phone both open the same web address and log
in with the same desk login. There is one database, one set of paper trades, one broker token and one
opening-model history.

The server runs all day, so the 9:10 opening prediction happens even when the laptop is off.

```
laptop browser ─┐
                ├─ https://<server-ip>.sslip.io ─ Caddy (HTTPS) ─ desk (127.0.0.1:8765) ─ data/desk.db
phone browser  ─┘                                                         └─ broker (Indstocks)
```

The server is an Oracle Cloud "Always Free" machine: an Ubuntu server with a real disk that never
sleeps. Its HTTPS certificate is free from Let's Encrypt. sslip.io is a free name that points at the
server's IP address, so you don't need to buy a domain.

## 1. An SSH key for the server (on the laptop, once)

In PowerShell:

```powershell
ssh-keygen -t ed25519 -f $HOME\.ssh\oracle_desk -C oracle-desk
```

Press Enter twice for no passphrase, or choose one.

This makes two files:
- `oracle_desk`: the private key. It stays on this laptop and you never share it.
- `oracle_desk.pub`: the public key. You give it to Oracle in step 3.

## 2. Oracle Cloud account

1. Go to https://www.oracle.com/cloud/free/ and click **Start for free**.
2. Choose **Home region: India South (Hyderabad)**. It has free servers available more often than
   Mumbai. You can't change the home region later.
3. A card is asked for to verify you. Always Free resources are not charged.
4. After sign-in, consider **Upgrade to Pay As You Go** in Billing. It still costs nothing while you
   stay within the Always Free limits. Oracle's terms say an idle Always Free server can be taken
   back, and the desk uses very little processor time, so it could look idle. That is widely
   reported not to apply to Pay As You Go accounts. Read Oracle's terms on that page before you
   upgrade.

## 3. Create the server

Menu → **Compute → Instances → Create instance**.

| Setting | Choose |
|---|---|
| Name | `desk` |
| Image | **Canonical Ubuntu 24.04** (Change image) |
| Shape | Change shape → **Ampere** → **VM.Standard.A1.Flex**, 1 OCPU, 6 GB memory |
| Networking | Create a new virtual cloud network and public subnet; **Assign a public IPv4 address**: yes |
| Add SSH keys | **Paste public keys** → paste the whole line from `oracle_desk.pub` (`Get-Content $HOME\.ssh\oracle_desk.pub`) |
| Boot volume | Default (about 47 GB) |

Click **Create**. When it says *Running*, copy the **Public IP address**.

- **Shape:** 1 OCPU and 6 GB is plenty, and leaves room in the free allowance.
- **"Out of capacity":** try again later, or pick another availability domain.

## 4. Open ports 80 and 443 in Oracle's firewall

Instance page → **Subnet** link → **Security Lists** → *Default Security List* → **Add Ingress Rules**.
Add two rules:

| Source CIDR | IP protocol | Destination port |
|---|---|---|
| `0.0.0.0/0` | TCP | `80` |
| `0.0.0.0/0` | TCP | `443` |

- **Port 80:** lets Let's Encrypt check the server and give it a certificate.
- **Port 443:** the desk over HTTPS.
- **The desk's own port:** stays closed. Only Caddy can reach it.

## 5. Install the desk (from the laptop)

In PowerShell, in the project folder, on the `cloud-server` branch:

```powershell
.\cloud\server.ps1 -Server <public-ip>
```

The first run:
- asks whether to trust the server's key (answer **yes**);
- installs Python, Caddy and the desk;
- asks you to choose the **desk login**, which is what you'll type on the laptop and the phone;
- prints the address, for example `https://152-67-1-2.sslip.io`.

## 6. Move this laptop's trades and history up (once)

Stop the laptop desk first, then:

```powershell
.\cloud\server.ps1 -Server <public-ip> -Action senddata
```

## 7. Every day

- Open the address on the phone or the laptop and log in.
- After 07:00, paste the day's Indstocks token in **Settings**. You can do this from the phone.
- At 9:10 the desk predicts the opening prices of every expiry by itself. It scores them after the
  open and saves the errors.

## Updating and backups

| What | Command |
|---|---|
| Send new code (the last commit of this branch) | `.\cloud\server.ps1 -Server <ip>` |
| Copy the server's database to the laptop | `.\cloud\server.ps1 -Server <ip> -Action backup` (saved in `data\server-backups\`) |
| See the desk's log | `.\cloud\server.ps1 -Server <ip> -Action logs` |
| Open a terminal on the server | `.\cloud\server.ps1 -Server <ip> -Action ssh` |

What sits where on the server:
- `/opt/optionselling/app`: the code.
- `/opt/optionselling/data`: the database.
- `/opt/optionselling/.config/optionselling`: the desk login and broker tokens. This is never in git.

The service is `optionselling-desk`. It restarts by itself if it stops, and at boot.

## More logins (a separate desk for each person)

Each extra login gets a desk of its own on the same server and the same address: its own database
(trade history, paper trades), simulator session, broker tokens, Telegram settings and exit guard, in
`/opt/optionselling/users/<name>`. Its services cannot read the first desk's folders, and the first
desk's services cannot read theirs. Both people open the same address; the login page sends each one to
their own desk.

1. List the person in `/opt/optionselling/desk_users`, one `name port` a line, lower-case name, a free port:

   ```
   bharat 8766
   ```

2. Choose their password on the server (it is asked for, never typed on the command line):

   ```
   sudo mkdir -p /opt/optionselling/users/bharat/.config/optionselling
   sudo chown -R desk:desk /opt/optionselling/users
   sudo -u desk -H env PYTHONPATH=/opt/optionselling/app /opt/optionselling/venv/bin/python -m optionselling.cli \
     set-login --username bharat --login-file /opt/optionselling/users/bharat/.config/optionselling/desk_login.json
   ```

3. Deploy as usual (`.\cloud\server.ps1 -Server <ip>`). It starts `optionselling-desk-bharat` and
   `optionselling-exits-bharat` and adds the routing to Caddy. Logs: `journalctl -u optionselling-desk-bharat`.

To remove someone, delete their line, deploy, then `sudo systemctl disable --now optionselling-desk-<name>
optionselling-exits-<name>`; their folder stays until you delete it.
