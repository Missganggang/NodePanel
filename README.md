# NodePanel

A panel for selling VLESS + TCP + REALITY access on several servers: customers, plans, payments,
subscriptions and servers in one place. It is written in Rust and drives Xray-core through its API,
so adding or cutting off one customer never disturbs another one's connection.

- **Server A** runs the panel. It can carry traffic itself, too.
- **Servers B, C, D …** run a small agent. The agent calls the panel, never the other way round, so
  these servers only need their customer port open. If the panel is down, they keep working.

## Install the panel on Server A

First open these ports in the firewall or security group of your hosting provider:

| Port | For |
|---|---|
| 8443 | the panel, subscriptions and the agents of the other servers |
| 80 | getting and renewing the free certificate from Let's Encrypt |
| 443 | customers |

Then run this on the server:

```sh
curl -fsSL https://github.com/Missganggang/NodePanel/releases/latest/download/install.sh | sh
```

It asks for the address, port, language and a name for this server; press Enter to take the
suggestion. Then it prints the address of the panel with user name and password. Keep that address:
the sign-in page only exists under its secret path.

Supported: Debian, Ubuntu, Rocky, Alma and Fedora with systemd, on x86_64 or ARM64. Tested on
Debian 13, Ubuntu 24.04 and AlmaLinux 9. One processor and 512 MB of memory are enough.

Without port 80 the panel uses a certificate of its own. It works the same, but browsers show a
warning and some apps refuse the subscription link, so the trusted certificate is worth having. It
also works for a plain IP address.

If you have a domain name, point it to Server A before you install, and give it as the address.
Should Server A get another IP address one day, for example because the old one is blocked, you only
change the name's entry, and all servers and subscriptions follow. At Cloudflare, set the entry to
**DNS only**: with their proxy in between, customers cannot connect and new servers are not
recognised correctly.

### Install without questions

Give the answers as options. `--yes` takes the suggestion for everything you leave out:

```sh
curl -fsSL https://github.com/Missganggang/NodePanel/releases/latest/download/install.sh |
  sh -s -- --yes --host panel.example.com --port 8443 --language zh --node "Server A"
```

`--no-node` only runs the panel on this server, without customers. `--no-acme` leaves out the
certificate from Let's Encrypt.

### Without access to GitHub

NodePanel and Xray both come from GitHub. The panel hands them to the other servers, so only Server
A needs access. If it has none, download `nodepanel.tar.gz` from the
[latest release](https://github.com/Missganggang/NodePanel/releases/latest) to your computer and
install it from there:

```sh
scp nodepanel.tar.gz root@SERVER_A:
ssh root@SERVER_A
tar xzf nodepanel.tar.gz
sh nodepanel-*/install.sh
```

Then do one of these on Server A, so that the panel gets Xray:

- Put the file there yourself, here for version 26.12.22 on x86_64 (on ARM64 it is
  `Xray-linux-arm64-v8a.zip` and `linux-arm64-v8a.zip`):

  ```sh
  D=/var/lib/nodepanel/xray-cache/26.12.22
  sudo install -d -o nodepanel -g nodepanel $D
  sudo install -o nodepanel -g nodepanel Xray-linux-64.zip $D/linux-64.zip
  ```

- Let the panel use a proxy, which also covers Telegram: `sudo systemctl edit nodepanel`, enter the
  two lines `[Service]` and `Environment=HTTPS_PROXY=http://127.0.0.1:1080`, then
  `sudo systemctl restart nodepanel`.

## Add servers B, C and D

In the panel: **Servers → Add a server**, enter a name, then choose one of two ways.

- **With a command.** Copy the line and run it on the new server, which needs `curl` for it. It works
  once, for 24 hours.
- **With the server's login.** Enter address, user and password or key. The panel installs
  everything over SSH and shows each step. The login is used once and not stored.

Leaving the destination site empty uses `www.apple.com`. Xray itself warns that Apple's names raise
the risk of an IP address being blocked in China, and the panel shows this warning. **Test** next to
the field tells whether another site is suitable, measured from that server.

## Apps for customers

One subscription link serves every app: it recognises Clash (mihomo) and sing-box and answers in
their format, and everyone else, such as v2rayN and v2rayNG, gets the usual list of links. Opened in
a browser it shows the customer their usage, a QR code and buttons for the apps.

Someone whose traffic is used up or whose time is over reads that in the app: the reason stands at
the top of the list of servers. Servers report every 10 seconds, so a customer can exceed the limit
by what they load in that time.

**The apps must be recent.** Since version 26.9.9, Xray servers refuse apps without a post-quantum
key exchange, because such apps give a server away. With the fingerprint `chrome`, which is the
default, these connect:

| What the app is built on | From version | Published |
|---|---|---|
| Xray, for example v2rayN and v2rayNG | 25.6.8 | June 2025 |
| mihomo, for example Clash Verge | 1.19.10 | May 2025 |
| sing-box | 1.14.5 | November 2026 |

Apps with a program of their own, such as Shadowrocket, are worth a try before you offer them. If
your customers cannot update, set the version on all servers to 26.3.27 under **Settings →
General**. It has two drawbacks: whenever a customer who is online gets cut off, it has to restart,
which interrupts everyone on that server for a few seconds; and old apps are easier to recognise for
whoever wants to block them.

## Move over from 3x-ui

**Settings → Backup and import → Move over from 3x-ui** takes the file that 3x-ui gives you under
**Backup & Restore → Back Up**. Do not copy `x-ui.db` instead: 3x-ui keeps its latest changes in a
second file, so the copy is outdated or even empty. The import brings over VLESS + TCP + REALITY
inbounds with keys, and their customers with UUID, limits, end date, used traffic and subscription
id. Other protocols are left out and listed.

3x-ui can keep running on the same server until the import is done, and its customers stay connected.
Then switch it off with `systemctl disable --now x-ui`. NodePanel takes over its ports, which
interrupts the customers for about ten seconds.

If several servers have a 3x-ui of their own, add them all and import each file to its server.
Customers with the same UUID become one, who may use all of them.

If 3x-ui ran an Xray version before 26.9.9, your customers' apps may be too old for the current one.
Then set 26.3.27 first, as described above, and change to the current version once they have updated.

## Look after it

| Task | How |
|---|---|
| Update | run the install command again on Server A; then update the agents under Servers |
| Back up | Settings → Backup and import. A copy is also made every night in `/var/lib/nodepanel/backups` |
| Move to a new machine | see below |
| Forgot the password | `sudo /opt/nodepanel/nodepanel panel reset-admin` |
| Forgot the address | `sudo /opt/nodepanel/nodepanel panel info` |
| Address or certificate broken | `sudo /opt/nodepanel/nodepanel panel set --help`, then `systemctl restart nodepanel` |
| Logs | `journalctl -u nodepanel` on Server A, `journalctl -u nodepanel-agent` on every server |
| Remove a server | **Delete** under Servers. It stops at once, or when it reaches the panel again |
| Remove the panel | the install command, ending in `sh -s -- --uninstall`. It also removes Server A's agent; the data stays in `/var/lib/nodepanel` |

### Move the panel to a new machine

Customers stay connected during the move, because their traffic does not go through the panel.

- **With a domain name:** make a backup, stop the old panel with `systemctl disable --now nodepanel`,
  install on the new machine, restore the backup there and point the name to it.
- **With a plain IP address:** first set the address of the new machine on the old panel, under
  **Settings → General**, with the certificate **Self-made**. The other servers learn it within
  seconds. Then go on as above. Customers need their new subscription link before their list of
  servers can update again.

If the old panel is already gone and its address with it, restore the latest backup on the new
machine and choose **Install** for every server. Customers, keys and traffic stay as they are.

If the old Server A carried customers itself, choose **Install** in its menu under **Servers** and
run that command on the new machine. The old one goes on serving the customers it knows, without
counting, until you stop it with `systemctl disable --now nodepanel-agent`.

## Use it from scripts

Create a token under **Settings → Account and security → API tokens**. A shop, for example, can
create and renew customers with it:

```sh
P=https://panel.example.com:8443/SECRET_PATH/api
curl -H "Authorization: Bearer $TOKEN" $P/customers?search=anna
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' $P/customers \
  -d '{"customer": {"name": "Anna", "plan_id": 1}, "use_plan": true, "amount_cents": 990}'
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' $P/customers/1/renew \
  -d '{"plan_id": 1, "amount_cents": 990, "reset_usage": true}'
```

The interface uses the same addresses for everything it does; they are listed in `src/panel/api`.

## Change it

```
src/panel   the panel: database, API for the interface, API for agents, jobs, Telegram
src/agent   the agent: talks to the panel, keeps Xray running and up to date
src/xray    Xray's gRPC API, configuration, keys, downloads
web         the interface (React)
packaging   installer for Server A and the release build
.github     tests every change and publishes new versions
```

```sh
(cd web && pnpm install && pnpm build)      # the interface, built into the program
cargo test                                  # add XRAY_BIN=/path/to/xray to test with a real Xray
sh packaging/build.sh                       # release/nodepanel.tar.gz; its first lines say
                                            # which tools it needs
```

To work on the interface, start a panel and run `PANEL=https://127.0.0.1:8443/SECRET_PATH pnpm dev`
in `web`.

The files in `proto` come from [Xray-core](https://github.com/XTLS/Xray-core) and are under the
[Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/).

### Publish a new version

Set the new number as `version` in `Cargo.toml`, run `cargo check` so that `Cargo.lock` follows,
and commit. Then:

```sh
git push
git tag v0.2.0
git push origin v0.2.0
```

GitHub runs the tests, builds the package and publishes it. From then on the install command
installs this version, and running it again on Server A updates the panel.
