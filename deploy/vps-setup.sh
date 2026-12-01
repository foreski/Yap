#!/bin/sh
# One-time setup for a fresh Ubuntu 24.04 / Debian 12 server (Oracle Cloud Always Free works).
#   ssh ubuntu@YOUR_IP 'sudo sh -s' < deploy/vps-setup.sh
set -eu

apt-get update
apt-get install -y ca-certificates curl unattended-upgrades

# Docker via Docker's official installer.
if ! command -v docker >/dev/null 2>&1; then
  curl -fsSL https://get.docker.com | sh
fi

# Firewall: SSH, HTTP (certificate issuance), HTTPS. Voice will add one UDP port later.
if [ -f /etc/iptables/rules.v4 ] && grep -q REJECT /etc/iptables/rules.v4; then
  # Oracle Cloud images ship iptables rules ending in REJECT; ufw rules would sit behind it.
  # Insert ACCEPTs ahead of the REJECT and persist them.
  for p in 80 443; do
    iptables -C INPUT -p tcp --dport "$p" -m state --state NEW -j ACCEPT 2>/dev/null ||
      iptables -I INPUT 5 -p tcp --dport "$p" -m state --state NEW -j ACCEPT
  done
  netfilter-persistent save
else
  apt-get install -y ufw
  ufw default deny incoming
  ufw default allow outgoing
  ufw allow 22/tcp
  ufw allow 80/tcp
  ufw allow 443/tcp
  ufw --force enable
fi

# Security updates on autopilot.
dpkg-reconfigure -f noninteractive unattended-upgrades

# Deploy dir owned by the login user so push.ps1 can scp into it.
mkdir -p /opt/yap
chown "${SUDO_USER:-root}" /opt/yap
echo "ready: run deploy/push.ps1 from your machine next"
