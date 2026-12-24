#!/bin/sh
# Installs the NodePanel panel on this server ("Server A"), or updates it:
#
#   curl -fsSL https://github.com/Missganggang/NodePanel/releases/latest/download/install.sh | sh
#
# It asks what it needs to know. Options come after "sh -s --":
#
#   ... | sh -s -- --host panel.example.com --port 8443 --yes
#   ... | sh -s -- --uninstall
#
# In an unpacked package, "sh install.sh" installs what lies next to it, without a download.
# Everything is inside functions, so if the download breaks off halfway, nothing runs.
set -eu

name=nodepanel
app=/opt/$name
data=/var/lib/$name
unit=/etc/systemd/system/$name.service
latest=https://github.com/Missganggang/NodePanel/releases/latest/download

host='' port='' language='' node='' yes='' uninstall='' acme=''

say() {
    printf '\n==> %s\n' "$*"
}

fail() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

# Whether there is somebody to ask. Standard input does not tell: the script itself may come
# through it.
can_ask() {
    [ -z "$yes" ] && (: </dev/tty) 2>/dev/null
}

ask() {
    # ask <question> <default>; prints the answer
    can_ask || {
        echo "$2"
        return
    }
    printf '%s [%s]: ' "$1" "$2" >/dev/tty
    read -r answer </dev/tty
    echo "${answer:-$2}"
}

read_options() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --host) host=$2 && shift ;;
            --port) port=$2 && shift ;;
            --language) language=$2 && shift ;;
            --node) node=$2 && shift ;;
            --no-node) node=- ;;
            --no-acme) acme=--no-acme ;;
            --yes | -y) yes=1 ;;
            --uninstall) uninstall=1 ;;
            *) fail "Unknown option $1" ;;
        esac
        shift
    done
}

main() {
    read_options "$@"
    [ "$(uname -s)" = Linux ] || fail "NodePanel runs on Linux servers."
    [ "$(id -u)" = 0 ] || as_root "$@"
    [ -d /run/systemd/system ] ||
        fail "This server does not use systemd. Debian, Ubuntu, Rocky, Alma and Fedora do."
    [ -z "$uninstall" ] || {
        remove
        exit 0
    }
    command -v curl >/dev/null || fail "Please install curl first: apt install curl, or dnf install curl"
    # The panel has an account of its own, which must be able to read what is installed here.
    umask 022

    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) fail "There is no NodePanel for this processor ($(uname -m))." ;;
    esac
    here=$(cd "$(dirname "$0")" && pwd)
    [ -f "$0" ] && [ -f "$here/nodepanel-linux-$arch" ] || download
    (cd "$here" && sha256sum -c --quiet SHA256SUMS) || fail "The package is damaged. Please get it again."

    if [ -f "$data/panel.db" ]; then
        update
    else
        install_new
    fi
}

# Runs the script again with sudo. If it came through a pipe, sudo needs a fresh copy.
as_root() {
    command -v sudo >/dev/null 2>&1 || fail "Please run this as root."
    if [ -f "$0" ]; then
        sudo sh "$0" "$@"
    else
        script=$(curl -fsSL "$latest/install.sh")
        printf '%s\n' "$script" | sudo sh -s -- "$@"
    fi
    exit
}

# Gets the package this script belongs to.
download() {
    command -v tar >/dev/null || fail "Please install tar first: apt install tar, or dnf install tar"
    say "Downloading NodePanel"
    here=$(mktemp -d)
    trap 'rm -rf "$here"' EXIT
    trap 'exit 1' HUP INT TERM
    curl -fSL --silent --show-error --connect-timeout 15 --speed-limit 1000 --speed-time 30 --retry 3 \
        "$latest/nodepanel.tar.gz" -o "$here/nodepanel.tar.gz" ||
        fail "This server cannot load NodePanel from GitHub. How to install it without:
    https://github.com/Missganggang/NodePanel#without-access-to-github"
    tar -xzf "$here/nodepanel.tar.gz" -C "$here" --strip-components=1 ||
        fail "The download is damaged. Please run the command again."
    rm "$here/nodepanel.tar.gz"
}

copy_program() {
    mkdir -p "$app"
    cp "$here/nodepanel-linux-$arch" "$app/nodepanel.new"
    chmod 755 "$app/nodepanel.new"
    "$app/nodepanel.new" --version >/dev/null || fail "The program does not run on this server."
    mv -f "$app/nodepanel.new" "$app/nodepanel"
    # The panel hands these to servers with another kind of processor.
    for file in "$here"/nodepanel-linux-*; do
        cp "$file" "$app/$(basename "$file").new"
        mv -f "$app/$(basename "$file").new" "$app/$(basename "$file")"
    done
}

update() {
    say "Updating the panel"
    systemctl stop "$name" 2>/dev/null || true
    # Newer versions may change the database, so keep a way back.
    cp -p "$data/panel.db" "$data/before-update.db"
    [ ! -f "$data/panel.db-wal" ] || cp -p "$data/panel.db-wal" "$data/before-update.db-wal"
    copy_program
    write_unit
    start || does_not_start
    say "Done. This is version $("$app/nodepanel" --version | cut -d ' ' -f 2)."
    echo "    Within a few minutes the panel updates the agents on the servers, one after the other,"
    echo "    unless you turned that off under Settings."
    as_panel panel info --dir "$data"
    # So it is after "--uninstall", which leaves the data.
    if [ -f /var/lib/nodepanel-agent/agent.json ] && [ ! -f /etc/systemd/system/nodepanel-agent.service ]; then
        say "Customers cannot use this server yet, because its agent was removed."
        echo "    In the panel under Servers, choose Install in the menu of this server."
    fi
}

install_new() {
    say "Installing the NodePanel panel"
    [ -n "$host" ] || host=$(ask "Domain or public IP address of this server" "$(public_address)")
    [ -n "$host" ] || fail "Please pass the address of this server with --host"
    while :; do
        [ -n "$port" ] || port=$(ask "Port for the panel" 8443)
        other=$(user_of_port "$port")
        [ -n "$other" ] || break
        echo "Port $port is already used by $other."
        can_ask || fail "Please choose another port with --port"
        port=''
    done
    [ -n "$language" ] || language=$(ask "Language of messages, en or zh" en)
    case "$language" in
        [Zz]* | 中*) language=zh ;;
        *) language=en ;;
    esac
    [ -n "$node" ] || node=$(ask "Name for this server as a VPN location, or - to only run the panel here" "Server A")

    copy_program
    id "$name" >/dev/null 2>&1 ||
        useradd --system --user-group --no-create-home --home-dir "$data" \
            --shell "$(command -v nologin || echo /bin/false)" "$name"
    mkdir -p "$data"
    chown "$name:$name" "$data"
    chmod 700 "$data"
    open_port 80
    open_port "$port"
    login=$(as_panel panel init --dir "$data" --host "$host" --port "$port" --language "$language" $acme) ||
        fail "$login"
    write_unit
    start || {
        show_login
        does_not_start
    }
    if [ "$node" != - ]; then
        say "Setting up this server as \"$node\""
        systemctl is-active --quiet nodepanel-agent || other=$(user_of_port 443 tu)
        command=$(as_panel panel add-node --dir "$data" "$node" --token)
        # shellcheck disable=SC2086 # three words: address, token, key
        set -- $command
        # This is between the panel and its own server, also where the internet needs a proxy.
        unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY
        { script=$(curl -fsSk ${3:+--pinnedpubkey "sha256//$3"} "$1/install/$2") && printf '%s\n' "$script" | sh; } ||
            say "This server could not be added. In the panel under Servers, choose Install in its menu."
        # About 3x-ui there was a message already.
        [ -z "$other" ] || systemctl is-active --quiet x-ui || {
            say "Port 443, meant for customers, is already used by $other."
            echo "    Stop that program, or choose another port in the panel under Inbounds."
        }
    fi
    say "The panel is ready."
    show_login
}

show_login() {
    say "Keep these details in a safe place:"
    printf '%s\n' "$login" | sed -n '/Address:/,$p'
}

# Prints the name of the program that listens on a port, or nothing if the port is free. The second
# word tells where to look: t for TCP, which is the default, u for UDP, tu for both.
user_of_port() {
    ss "-Hlnp${2:-t}" "sport = :$1" 2>/dev/null | sed -n 's/.*users:(("\([^"]*\)".*/\1/p' | head -n 1
}

# Runs the program with the rights of the panel's own account, plus the one to open port 80.
as_panel() {
    if command -v setpriv >/dev/null 2>&1; then
        setpriv --reuid "$name" --regid "$name" --init-groups --inh-caps=-all,+net_bind_service \
            --ambient-caps=-all,+net_bind_service "$app/nodepanel" "$@"
    else
        su -s /bin/sh "$name" -c 'exec "$0" "$@"' "$app/nodepanel" "$@"
    fi
}

public_address() {
    # The address of the interface that leads to the internet. Behind NAT it is a private one,
    # which is why the question can be answered differently.
    address=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p')
    case "$address" in
        '' | 10.* | 192.168.* | 172.1[6-9].* | 172.2[0-9].* | 172.3[01].* | 100.6[4-9].* | 100.[7-9]?.* | 100.1[01]?.* | 100.12[0-7].*)
            curl -4 -fsS --max-time 8 https://api.ipify.org 2>/dev/null || echo "$address" ;;
        *) echo "$address" ;;
    esac
}

open_port() {
    if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q '^Status: active'; then
        ufw allow "$1/tcp" >/dev/null && echo "Opened port $1 in ufw"
    elif command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
        firewall-cmd --quiet --permanent --add-port="$1/tcp" &&
            firewall-cmd --quiet --add-port="$1/tcp" && echo "Opened port $1 in firewalld"
    fi
}

# Tells whether the panel runs.
start() {
    systemctl daemon-reload
    systemctl enable --quiet "$name"
    systemctl restart "$name"
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        sleep 1
        systemctl is-active --quiet "$name" || break
        journalctl -u "$name" --since '-20s' --no-pager 2>/dev/null | grep -q 'is ready at' && return 0
    done
    systemctl is-active --quiet "$name"
}

does_not_start() {
    fail "The panel does not start. See: journalctl -u $name -n 50"
}

write_unit() {
    cat >"$unit" <<UNIT
[Unit]
Description=NodePanel panel
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
User=$name
Group=$name
ExecStart=$app/nodepanel panel run --dir $data
Restart=always
RestartSec=3
TimeoutStopSec=15
LimitNOFILE=65536
# For Let's Encrypt on port 80, and for a panel on port 443.
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectHome=yes
ProtectSystem=strict
ReadWritePaths=$data
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
LockPersonality=yes

[Install]
WantedBy=multi-user.target
UNIT
}

remove() {
    for service in nodepanel nodepanel-agent; do
        [ -f "/etc/systemd/system/$service.service" ] || continue
        systemctl disable --quiet --now "$service" 2>/dev/null || true
        rm -f "/etc/systemd/system/$service.service"
        rm -rf "/opt/${service:?}"
        say "Removed $service"
    done
    systemctl daemon-reload
    echo "The data is still in $data and /var/lib/nodepanel-agent. Delete it yourself if you do not need it."
}

main "$@"
