---
name: remote-linux-vm
description: Prepare a fresh remote Ubuntu/Debian Linux VM over SSH for Kageha native remote jobs, Chromium browser, and X11 desktop control, and return its trusted host key.
---

# remote-linux-vm

When the user asks to prepare or connect a remote Linux VM (giving host/IP, SSH user, and private key path):

1. **Install prerequisites on the remote VM over SSH** (`ssh -i <key> <user>@<host>`):
   - Packages: `curl`, `socat`, `xvfb`, `xauth`, `openbox`, `xdotool`, `scrot`, `xterm`, `util-linux`, plus a Chromium-based browser (`google-chrome-stable` `.deb` on Ubuntu 24.04+ or `chromium`).
   - Copy Kageha's `kageha-linux-session` helper (from the local bundle `bin/kageha-linux-session` or repo `packaging/linux/kageha-linux-session`) to `/usr/local/bin/kageha-linux-session` (`chmod 755`).
   - Enable linger for the SSH user (`sudo loginctl enable-linger "$USER"`). On Ubuntu 24.04+, allow unprivileged user namespaces if Chromium/bwrap requires it (`sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`).
2. **Verify readiness** on the VM: run `/usr/local/bin/kageha-linux-session probe` and confirm it prints `jobs`, `browser`, and `desktop`.
3. **Return connection details** for **Settings → Remote VMs**:
   - Host/IP, SSH user, local private key path, and the VM's `ssh-ed25519` public key (`/etc/ssh/ssh_host_ed25519_key.pub`) + SHA256 fingerprint (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`).
   - Remind the user they can click **Settings → Remote VMs → Add remote VM → Fetch key**, confirm the fingerprint matches, save, and select the VM from the chat header.
