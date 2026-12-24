#!/bin/sh
# NodePanel: connects this server to its panel.
#
# Everything is inside one function, so if the download breaks off halfway, nothing runs.
set -eu

main() {
    url=@URL@
    token=@TOKEN@
    pin=@PIN@
    trusted=@TRUSTED@
    ports=@PORTS@
    bbr=@BBR@
    sum_x86_64=@SUM_X86_64@
    sum_aarch64=@SUM_AARCH64@
    # Set when the panel already copied the program here over SSH.
    program=${NODEPANEL_PROGRAM:-}

    name=nodepanel-agent
    app=/opt/$name
    data=/var/lib/$name

    [ "$(uname -s)" = Linux ] || fail "NodePanel servers run Linux."
    [ "$(id -u)" = 0 ] || as_root
    [ -d /run/systemd/system ] ||
        fail "This server does not use systemd. Debian, Ubuntu, Rocky, Alma and Fedora do."
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 sum=$sum_x86_64 ;;
        aarch64 | arm64) arch=aarch64 sum=$sum_aarch64 ;;
        *) fail "There is no NodePanel for this processor ($(uname -m))." ;;
    esac
    [ -n "$sum" ] || fail "The panel has no program for $arch servers. Reinstall the panel from the full package."
    # Some servers give new files to root alone, but the agent has an account of its own.
    umask 022

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    if [ -n "$program" ]; then
        cp "$program" "$work/nodepanel"
    else
        say "Downloading the agent"
        fetch "bin/linux/$arch" -o "$work/nodepanel"
    fi
    [ "$(sha256sum "$work/nodepanel" | cut -d ' ' -f 1)" = "$sum" ] ||
        fail "The download is damaged. Please run the command again."
    mkdir -p "$app"
    cp "$work/nodepanel" "$app/nodepanel.new"
    chmod 755 "$app/nodepanel.new"
    # Tried in its final place: some servers do not run anything from the temporary directory.
    "$app/nodepanel.new" --version >/dev/null 2>&1 || fail "The program does not run on this server."

    if systemctl is-active --quiet "$name"; then
        say "Stopping the agent that is already here"
        systemctl stop "$name"
    fi
    if ! id "$name" >/dev/null 2>&1; then
        nologin=$(command -v nologin || echo /bin/false)
        useradd --system --user-group --no-create-home --home-dir "$data" --shell "$nologin" "$name"
    fi
    mkdir -p "$data"
    chmod 700 "$data"
    # Renaming replaces the file in one step, also when an old copy is still open somewhere.
    mv -f "$app/nodepanel.new" "$app/nodepanel"

    [ "$bbr" = true ] && enable_bbr
    case "$ports" in */udp*) allow_large_buffers ;; esac
    open_ports
    write_service

    say "Joining the panel"
    set -- agent join --dir "$data" --url "$url" --token "$token"
    [ -z "$pin" ] || set -- "$@" --pin "$pin"
    "$app/nodepanel" "$@" || fail "This server could not join the panel."
    chown -R "$name:$name" "$app" "$data"

    systemctl daemon-reload
    systemctl enable --quiet "$name"
    systemctl restart "$name"
    sleep 2
    systemctl is-active --quiet "$name" ||
        fail "The agent does not start. See: journalctl -u $name -n 50"
    say "Done. This server appears as online in the panel within a few seconds."
    if systemctl is-active --quiet x-ui; then
        say "3x-ui runs here, too. Its customers stay connected until you move them over:"
        echo "    1. In 3x-ui, get the file under Backup & Restore, Back Up."
        echo "    2. Import it in the panel under Settings, Backup and import."
        echo "    3. When the panel tells you to, switch off 3x-ui: systemctl disable --now x-ui"
        echo "    This server then takes over its ports within seconds."
    fi
}

say() {
    printf '==> %s\n' "$*"
}

fail() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

# Loads something from the panel, after checking that it really is the panel.
fetch() {
    path=$1 && shift
    set -- "$@" -fSL --silent --show-error --connect-timeout 15 --retry 3
    [ "$trusted" = true ] || set -- "$@" -k --pinnedpubkey "sha256//$pin"
    curl "$@" "$url/$path" || fail "The panel could not be reached at $url"
}

# A script that came through a pipe cannot be started again, so sudo gets a fresh copy.
as_root() {
    command -v sudo >/dev/null 2>&1 || fail "Please run this as root."
    [ "$bbr" = true ] && options='' || options='?bbr=0'
    script=$(fetch "install/$token$options")
    printf '%s\n' "$script" | sudo sh
    exit
}

# A better way to control sending speed; noticeably faster on long or lossy routes.
enable_bbr() {
    [ "$(cat /proc/sys/net/ipv4/tcp_congestion_control)" = bbr ] && return 0
    modprobe tcp_bbr 2>/dev/null || true
    if grep -qw bbr /proc/sys/net/ipv4/tcp_available_congestion_control; then
        printf 'net.core.default_qdisc = fq\nnet.ipv4.tcp_congestion_control = bbr\n' \
            >/etc/sysctl.d/90-nodepanel-bbr.conf
        sysctl -q -p /etc/sysctl.d/90-nodepanel-bbr.conf >/dev/null 2>&1 &&
            say "Turned on BBR" || say "BBR could not be turned on; everything works without it"
    else
        say "This kernel has no BBR; everything works without it"
    fi
}

# Hysteria2 is slow on fast lines without room for the packets that arrive while it is busy.
allow_large_buffers() {
    wanted=7500000
    for direction in rmem wmem; do
        now=$(cat "/proc/sys/net/core/${direction}_max" 2>/dev/null || echo "$wanted")
        [ "$now" -ge "$wanted" ] || echo "net.core.${direction}_max = $wanted"
    done >"$work/buffers"
    [ -s "$work/buffers" ] || return 0
    cp "$work/buffers" /etc/sysctl.d/90-nodepanel-udp.conf
    sysctl -q -p /etc/sysctl.d/90-nodepanel-udp.conf >/dev/null 2>&1 || true
}

# Each port comes with its protocol, such as 443/udp.
open_ports() {
    for port in $ports; do
        if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q '^Status: active'; then
            ufw allow "$port" >/dev/null && say "Opened port $port in ufw"
        elif command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
            firewall-cmd --quiet --permanent --add-port="$port" &&
                firewall-cmd --quiet --add-port="$port" && say "Opened port $port in firewalld"
        fi
    done
}

write_service() {
    cat >/etc/systemd/system/$name.service <<UNIT
[Unit]
Description=NodePanel agent
After=network-online.target
Wants=network-online.target
# Never give up starting it: customers depend on it, and nobody may be watching.
StartLimitIntervalSec=0

[Service]
User=$name
Group=$name
ExecStart=$app/nodepanel agent run --dir $data
Restart=always
RestartSec=1
# The agent ends with this code after it was removed from the panel.
RestartPreventExitStatus=78
# Ask the agent to stop; it stops Xray itself and delivers the last traffic counts.
KillMode=mixed
TimeoutStopSec=20
LimitNOFILE=1048576
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectHome=yes
ProtectSystem=strict
ReadWritePaths=$app $data
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
LockPersonality=yes

[Install]
WantedBy=multi-user.target
UNIT
}

main
