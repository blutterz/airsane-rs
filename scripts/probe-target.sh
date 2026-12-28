#!/usr/bin/env bash
# Who really answers on 8090, and where do the escl: devices come from?
set -u
echo "=== avahi services on the LAN:"
timeout 6 avahi-browse -at 2>/dev/null | grep -iE "escl|uscan|epson|scanner" | head -20
echo "=== listening sockets:"
ss -ltnp 2>/dev/null | grep -E ":80|:8090|:631" | head -10
echo "=== GET / on 127.0.0.1:8090 (who serves it):"
curl -s -m 3 -D - -o /tmp/root.html "http://127.0.0.1:8090/" 2>&1 | head -12
echo "--- body head:"; head -c 300 /tmp/root.html 2>/dev/null; echo
echo "=== GET /eSCL/Capabilities on 8090:"
curl -s -m 3 -o /dev/null -w "status=%{http_code} bytes=%{size_download}\n" "http://127.0.0.1:8090/Capabilities.xml"
echo "=== does a host answer eSCL by itself? pass them in: PROBE_HOSTS='192.168.1.4 192.168.1.5'"
for ip in ${PROBE_HOSTS:-}; do
  curl -s -m 2 -o /dev/null -w "  http://$ip:80/escl -> %{http_code}\n" "http://$ip/escl/Capabilities/Scanner"
done
echo "=== airsaned options.conf:"
cat /etc/airsane/options.conf 2>/dev/null | head -20
echo "=== airsaned version / unit:"
/usr/local/bin/airsaned --version 2>&1 | head -2
systemctl cat airsaned.service 2>/dev/null | grep -E "ExecStart|User|Restart" | head -5
