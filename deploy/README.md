# Deploying your own Yap server (free)

The official instance at `api.foreskin.dev` is **not** deployed this way. It is the Cloudflare Worker
in [`server/worker`](../server/worker), where Cloudflare's edge terminates TLS and runs the code —
no VM, no Caddy, no origin server (see
[SECURITY.md](../SECURITY.md#where-the-official-server-runs)).

This guide is the other path: the Rust server on a box you own, with Caddy ending TLS on that box,
so no third party sits in front of it. Host: an Oracle Cloud **Always Free** ARM VM ($0, no time
limit), or any Debian 12 / Ubuntu 24.04 machine.

## 1. Create the VM

1. Sign up at cloud.oracle.com. A card is required for identity checks; Always Free resources aren't charged.
   Pick your home region carefully: Always Free ARM capacity only exists there, and it can't be changed later.
2. Compute -> Instances -> Create instance:
   - Image: **Canonical Ubuntu 24.04**
   - Shape: **Ampere VM.Standard.A1.Flex**, 1 OCPU / 6 GB is plenty (free up to 4 OCPU / 24 GB total)
   - Add your SSH public key. Note the public IP.
   - If it says "out of capacity", retry later or in another availability domain.
3. Open the ports in Oracle's network firewall: Instance -> Subnet -> Security List -> Add Ingress Rules:
   source `0.0.0.0/0`, TCP, destination ports `80,443`. (Repeat with `::/0` if you enabled IPv6.)

Heads-up: Oracle may reclaim Always Free VMs that sit nearly idle for 7 days. Upgrading the account to Pay As You Go (still $0 while you stay inside the free limits) stops that.

## 2. DNS in Cloudflare (foreskin.dev -> DNS)

| Type | Name | Content | Proxy status |
|---|---|---|---|
| A | `chat` | VM public IP | **DNS only** (grey cloud) |
| CNAME | `yap` | `foreski.github.io` | **DNS only** (website) |

Proxied (orange) would make Cloudflare decrypt all traffic for your host, which defeats the point of
running your own box. Keep both grey. The official API host is the exception, and not by accident:
it *is* a Worker, so Cloudflare is the server rather than a middleman.

## 3. One-time VM setup

```
ssh ubuntu@VM_IP 'sudo sh -s' < deploy/vps-setup.sh
```

Installs Docker (official installer), opens 80/443 in the VM's own firewall (handles Oracle's preset iptables rules), and turns on automatic security updates.

## 4. Deploy (and every update after)

```
powershell -File deploy/push.ps1 -Server ubuntu@VM_IP -Domain chat.example.com
```

Copies the source over SSH, builds the server image on the VM (ARM build, a few minutes the first time) and restarts it. Caddy gets the certificate on first request.

Check: `https://chat.example.com/api/v1/health` returns `ok`.

## Data

- Everything lives in the `yap-data` Docker volume (`/data/yap.db`).
- Backup: `ssh ubuntu@VM_IP 'sudo docker run --rm -v deploy_yap-data:/d -v /home/ubuntu:/b debian:bookworm-slim cp /d/yap.db /b/yap-backup.db'`
- Caddy keeps no request logs. The server logs no IPs.

## Any other Linux box works too

Same steps 2-4 on any Debian 12 / Ubuntu 24.04 machine with a public IP (use `root@` or a sudo user).
