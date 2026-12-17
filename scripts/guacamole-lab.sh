#!/bin/bash
# A disposable Apache Guacamole SSH connection for testing Guac Bridge.
# Run with bash on macOS 26+ (Apple container) or Linux (Docker).
set -euo pipefail
umask 077

if [[ $(uname -s) == Darwin ]]; then
    runtime=container
    ssh_platform=(--platform linux/amd64 --rosetta)
else
    runtime=docker
    ssh_platform=(--platform linux/amd64)
fi
for tool in "$runtime" jq curl openssl; do
    command -v "$tool" >/dev/null || { echo "Missing command: $tool" >&2; exit 1; }
done

lab="guac-lab-$(openssl rand -hex 5)"
known_hosts=
base=http://127.0.0.1:18080/guacamole
# Guacamole encodes the connection name, type and data source as lab\0c\0default.
url="$base/#/client/bGFiAGMAZGVmYXVsdA=="
USER_PASSWORD=$(openssl rand -hex 10)
export USER_PASSWORD

address() {
    # Apple container includes the prefix length. Docker reports the bare IP.
    "$runtime" inspect "$1" | jq -er '
        .[0] | (.status.networks[0].ipv4Address // .NetworkSettings.Networks[].IPAddress)
        | split("/")[0] | select(length > 0)'
}

cleanup() {
    # Finish teardown even when an interrupted pipe has closed stdout.
    trap '' INT TERM HUP PIPE
    set +e
    echo "Removing $lab" >&2
    if [[ -n $known_hosts ]]; then rm -f -- "$known_hosts"; fi
    for role in web guacd ssh; do
        if "$runtime" inspect "$lab-$role" >/dev/null 2>&1; then
            if [[ $runtime == docker ]]; then
                docker rm --force --volumes "$lab-$role" >/dev/null
            else
                container rm --force "$lab-$role" >/dev/null
            fi
        fi
    done
    "$runtime" network rm "$lab" >/dev/null
}

echo "Starting $lab with $runtime"
"$runtime" network create --internal "$lab" >/dev/null
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
known_hosts=$(mktemp "${TMPDIR:-/tmp}/guac-lab.XXXXXXXX")

# Only the SSH server needs x86-64 for the v6 helper. Apple uses Rosetta.
# LinuxServer OpenSSH 10.3_p1-r2-ls247 listens on port 2222.
"$runtime" run -d --name "$lab-ssh" --network "$lab" "${ssh_platform[@]}" \
    -e USER_NAME=lab -e PASSWORD_ACCESS=true -e USER_PASSWORD \
    docker.io/linuxserver/openssh-server@sha256:8cdd15198d23b44b2d5f2c229927f02f02a4cdce2e11cb430d0ef406160fb210
"$runtime" run -d --name "$lab-guacd" --network "$lab" docker.io/guacamole/guacd:1.6.0
ssh_ip=$(address "$lab-ssh")
guacd_ip=$(address "$lab-guacd")

for ((i=0; i<45; i++)); do
    if "$runtime" exec "$lab-ssh" nc -z 127.0.0.1 2222 >/dev/null 2>&1; then break; fi
    sleep 1
done
if [[ $i == 45 ]] || [[ $("$runtime" exec "$lab-ssh" uname -m) != x86_64 ]]; then
    echo "The x86-64 SSH server did not start. On Apple silicon, check Rosetta." >&2
    "$runtime" logs "$lab-ssh" >&2
    exit 1
fi
key=$("$runtime" exec "$lab-ssh" cat /config/ssh_host_keys/ssh_host_ecdsa_key.pub | cut -d' ' -f1,2)
printf '[127.0.0.1]:2222 %s\n' "$key" > "$known_hosts"

# File authentication keeps the lab self-contained. No database or host mounts.
"$runtime" run -d --name "$lab-web" --network "$lab" -p 127.0.0.1:18080:8080 \
    -e GUACD_HOSTNAME="$guacd_ip" -e GUACAMOLE_HOME=/tmp/lab \
    -e SSH_HOST="$ssh_ip" -e SSH_KEY="$key" -e USER_PASSWORD \
    docker.io/guacamole/guacamole:1.6.0 /bin/sh -ec '
    umask 077
    mkdir "$GUACAMOLE_HOME"
    cat > "$GUACAMOLE_HOME/user-mapping.xml" <<XML
<user-mapping>
  <authorize username="lab" password="$USER_PASSWORD">
    <connection name="lab">
      <protocol>ssh</protocol>
      <param name="hostname">$SSH_HOST</param>
      <param name="port">2222</param>
      <param name="host-key">[$SSH_HOST]:2222 $SSH_KEY</param>
      <param name="username">lab</param>
      <param name="password">$USER_PASSWORD</param>
    </connection>
  </authorize>
</user-mapping>
XML
    unset USER_PASSWORD
    exec /opt/guacamole/bin/entrypoint.sh'
if [[ $runtime == docker ]]; then
    # Docker needs a non-internal interface to publish the loopback port.
    docker network connect bridge "$lab-web"
fi

echo "Waiting for Guacamole to accept the temporary login..."
for ((i=0; i<90; i++)); do
    if printf %s "$USER_PASSWORD" | curl -qfs --noproxy '*' --max-time 3 \
        -d username=lab --data-urlencode password@- "$base/api/tokens" | jq -e '.authToken' >/dev/null; then
        break
    fi
    sleep 1
done
if [[ $i == 90 ]]; then
    echo "Guacamole did not start. Check whether port 18080 is free." >&2
    "$runtime" logs "$lab-web" >&2
    exit 1
fi

cat <<EOF

Guacamole and SSH use the same temporary login.
  Username    lab
  Password    $USER_PASSWORD
  URL         $url

In Guac Bridge select SSH and set both ports to 2222, or run in a second terminal
  guac-bridge ssh '$url' --user lab --no-keyring --remote-port 2222

Verify that SSH prints x86_64
  ssh -F /dev/null -o UserKnownHostsFile='$known_hosts' -p 2222 lab@127.0.0.1 uname -m

When finished, stop the test bridge
  guac-bridge stop --host 127.0.0.1 --port 2222

Press Return here to remove this lab.
EOF
read -r _ || true
