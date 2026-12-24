# NodePanel

A panel for selling VLESS + TCP + REALITY and Hysteria2 access on several servers: customers, plans,
payments, subscriptions, servers and exit IPs in one place. It is written in Rust and drives
Xray-core through its API, so adding or cutting off one customer never disturbs another one's
connection.

- **Server A** runs the panel. It can carry traffic itself, too.
- **Servers B, C, D …** run a small agent. The agent calls the panel, never the other way round, so
  these servers only need their customer port open. If the panel is down, they keep working.
- **Exit IPs** are SOCKS5 servers that customers leave through, if you want them to have another IP
  address than the server's own. Paste a list with logins, and each line becomes a VLESS address, a
  Hysteria2 address and a subscription link.

## Install the panel on Server A

First open these ports in the firewall or security group of your hosting provider:

| Port | For |
|---|---|
| 8443 TCP | the panel, subscriptions and the agents of the other servers |
| 80 TCP | getting and renewing the free certificate from Let's Encrypt |
| 443 TCP and UDP | customers: VLESS uses TCP, Hysteria2 uses UDP |

Then run this on the server:

```sh
curl -fsSL https://github.com/Missganggang/NodePanel/releases/latest/download/install.sh | sh
```

It asks for the address, port, language and a name for this server; press Enter to take the
suggestion. Then it prints the address of the panel with user name and password. Keep that address:
the sign-in page only exists under its secret path.

Supported: Debian, Ubuntu, Rocky, Alma and Fedora with systemd, on x86_64 or ARM64. Tested on
Debian 13, Ubuntu 24.04 and AlmaLinux 9. One processor and 512 MB of memory are enough; with
thousands of customers who each have an exit IP of their own, take 1 GB for every server.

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

In the panel: **Servers → Add a server**. Enter a name and, better still, a domain name of its own.
Then choose one of two ways.

- **With the server's login.** Enter address, user and password or key. The panel signs in over SSH,
  installs everything, opens the ports in the server's firewall and shows each step. The login is
  used once and not stored.
- **With a command.** Copy the line and run it on the new server, which needs `curl` for it. The
  command stays the same and can be used again at any time.

Many hosting providers have a firewall of their own in front of the server. Open port 443 there, for
TCP and UDP. At the end the panel tests both from outside and tells you what does not get through.

### Change a server without new QR codes

Give every server a **domain name**, such as `tokyo.example.com`. Links and QR codes then contain
this name instead of an IP address. The panel shows which record to create and checks where it
leads. At Cloudflare, set the record to **DNS only**.

To move to another machine, run the same install command there, or choose **Move to another
machine** in the menu of the server and enter the login of the new one. Keys, customers and links
stay as they are. Then change the IP address in the domain's record. The old machine goes on serving
customers for a week, or longer while the domain still leads to it. You can stop it earlier under
**Servers**.

Without a domain, links contain the IP address. After a move, apps with a subscription link get the
new one by themselves, but single links and their QR codes have to be handed out again.

Whoever has the install command can put a machine of their own in the place of the server, so keep
it like a password. Telegram tells you when that happens, and **Replace it** next to the command
makes a new one.

### The destination site

REALITY makes your server look like a well-known site to whoever watches the line. Leaving the field
empty uses `www.apple.com`. Xray itself warns that Apple's names raise the risk of an IP address
being blocked in China, and the panel shows this warning. **Show recommended sites** offers about
twenty others that have everything REALITY needs, by region. **Test all from the server** tells
which of them answer it fastest.

Decide before you hand out links: the site is a part of them.

## Exit IPs

Websites normally see the IP address of your server. To give customers another one, add SOCKS5
servers under **Exit IPs → Add exit IPs**:

1. Paste the list of your provider, one server per line, with or without a login, up to 2,000 at a
   time. All usual formats are understood, such as `host:port:user:password`,
   `user:password@host:port` and `socks5://user:password@host:port`. What follows `#` becomes the
   name.
2. Your servers check every exit: whether the login works, which IP address and country sites see,
   and whether UDP gets through. Meanwhile choose who gets them: a new customer for each exit, one
   new customer with all of them, or customers who are there already. They can also wait in the
   pool.
3. Take the result: VLESS address, Hysteria2 address, subscription link and QR codes of every
   customer, to copy one by one, all together or as a CSV file.

What is good to know:

- One customer can have several exits. Each one is an entry of its own in the app.
- If a SOCKS5 server fails or its rental ends, **put another one behind the exit**. The links and QR
  codes of its customers stay the same. To do this for many at once, select them and paste as many
  new servers.
- Exits with customers are checked every five minutes. Telegram tells you when one fails and when it
  works again, and three days before its rental ends, if you entered the date.
- While an exit does not work, its connections are closed. Nobody leaves through the server's own
  address instead.
- Many SOCKS5 servers do not pass on UDP. Websites work all the same, but some games and calls do
  not. The list shows which exits these are.

## Hysteria2

It runs over UDP beside VLESS and has the same port number. On lines that lose packets it is often
faster, and it gives customers a second way in. New servers have it from the start. For a server
from before, press **Add it to …** under **Inbounds**, then run **Install again** in the menu of the
server once, which opens the UDP port in its firewall.

- It needs no domain and no certificate of yours: the panel makes one for each server, and the links
  contain its fingerprint.
- Some networks block or slow down UDP. Customers then choose the VLESS entry of the same server.
- When the time or the traffic of a customer is used up, their connections end at once. After you
  renew them, their app goes on by itself. There is one exception: if a server has routing rules of
  your own that send some sites elsewhere, a Hysteria2 app may have to be switched off and on.

## What counts as traffic

Upload and download together, which is recommended, only download, or only upload: choose it for
everyone under **Settings → General**, or for a single plan or customer. A change applies to traffic
from then on. The statistics always show both directions.

## Apps for customers

One subscription link serves every app: it recognises Clash (mihomo) and sing-box and answers in
their format, and everyone else, such as v2rayN and v2rayNG, gets the usual list of links. It
contains VLESS and Hysteria2 for every server and every exit IP of the customer. Opened in a browser
it shows the customer their usage, a QR code and buttons for the apps.

Someone whose traffic is used up or whose time is over reads that in the app: the reason stands at
the top of the list of servers. Servers report every 10 seconds, so a customer can exceed the limit
by what they load in that time.

**The apps must be recent.** Since version 26.9.9, Xray servers refuse VLESS apps without a
post-quantum key exchange, because such apps give a server away. With the fingerprint `chrome`,
which is the default, these connect:

| What the app is built on | From version | Published |
|---|---|---|
| Xray, for example v2rayN and v2rayNG | 25.6.8 | June 2025 |
| mihomo, for example Clash Verge | 1.19.10 | May 2025 |
| sing-box | 1.14.5 | November 2026 |

Apps with a program of their own, such as Shadowrocket, are worth a try before you offer them.

## Move over from 3x-ui

**Settings → Backup and import → Move over from 3x-ui** takes the file that 3x-ui gives you under
**Backup & Restore → Back Up**. Do not copy `x-ui.db` instead: 3x-ui keeps its latest changes in a
second file, so the copy is outdated or even empty. The import brings over VLESS + TCP + REALITY
inbounds with keys, and their customers with UUID, limits, end date, used traffic and subscription
id. SOCKS5 servers that 3x-ui sends customers or inbounds to become exit IPs, and the customers go
on leaving through them. If the server has Hysteria2 here, they get that as well. Other protocols
are left out and listed.

3x-ui can keep running on the same server until the import is done, and its customers stay
connected. Then switch it off with `systemctl disable --now x-ui`. NodePanel takes over its ports,
which interrupts the customers for about ten seconds.

If several servers have a 3x-ui of their own, add them all and import each file to its server.
Customers with the same UUID become one, who may use all of them.

If 3x-ui ran an Xray version before 26.9.9, some of your customers' apps may be too old for the
current one. Have them update before you switch off 3x-ui.

## Look after it

| Task | How |
|---|---|
| Update | run the install command again on Server A. The panel then updates the other servers one after the other, as long as the last one has come back; connections through each are interrupted for a few seconds |
| Back up | Settings → Backup and import. A copy is also made every night in `/var/lib/nodepanel/backups` |
| Move a server | see [above](#change-a-server-without-new-qr-codes) |
| Move the panel | see below |
| Forgot the password | `sudo /opt/nodepanel/nodepanel panel reset-admin` |
| Forgot the address | `sudo /opt/nodepanel/nodepanel panel info` |
| Address or certificate broken | `sudo /opt/nodepanel/nodepanel panel set --help`, then `systemctl restart nodepanel` |
| Logs | `journalctl -u nodepanel` on Server A, `journalctl -u nodepanel-agent` on every server |
| Remove a server | **Delete** under Servers. It stops at once, or when it reaches the panel again |
| Remove the panel | the install command, ending in `sh -s -- --uninstall`. It also removes Server A's agent; the data stays in `/var/lib/nodepanel` |

### Move the panel to a new machine

Customers stay connected during the move, because their traffic does not go through the panel.

- **With a domain name:** make a backup, stop the old panel with `systemctl disable --now
  nodepanel`, install on the new machine, restore the backup there and point the name to it.
- **With a plain IP address:** first set the address of the new machine on the old panel, under
  **Settings → General**, with the certificate **Self-made**. The other servers learn it within
  seconds. Then go on as above. Customers need their new subscription link before their list of
  servers can update again.

If the old panel is already gone and its address with it, restore the latest backup on the new
machine and choose **Install again** for every server. Customers, keys and traffic stay as they are.

If the old Server A carried customers itself, then choose **Move to another machine** in its menu
under **Servers** and enter the login of the new machine, or run the command there. Do it right
away: unless Server A has a domain name of its own, its links contain the panel's and already lead
to the new machine. The old one goes on serving customers for a week, or until you stop it under
**Servers**.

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

The same with an exit IP. The first call answers with the number of the exit, here 7, the second one
with the number of the customer, here 2, and the third one with the VLESS and Hysteria2 addresses
and the subscription link of as many customers as you name:

```sh
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' $P/exits -d '{"servers":
  [{"server": {"host": "203.0.113.5", "port": 1080, "username": "user", "password": "secret"}}]}'
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' $P/customers \
  -d '{"customer": {"name": "Ben", "plan_id": 1, "lines": [{"exit_id": 7}]}, "use_plan": true}'
curl -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' $P/customers/addresses \
  -d '{"ids": [2]}'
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
git tag v0.3.0
git push origin v0.3.0
```

GitHub runs the tests, builds the package and publishes it. From then on the install command
installs this version, and running it again on Server A updates the panel.
