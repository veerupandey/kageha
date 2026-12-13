---
name: remote-linux-vm
description: Prepare a remote Linux VM over SSH for Kageha native remote jobs, browser, and X11 desktop control.
---

# remote-linux-vm

When asked to prepare a remote Linux VM over SSH:

- Install Kageha's `kageha-linux-session` helper (from the local bundle `share/kageha/linux/kageha-linux-session` or repo `packaging/linux/kageha-linux-session`) at `/usr/local/bin/kageha-linux-session` (`0755`), plus whatever dependencies `/usr/local/bin/kageha-linux-session probe` requires (systemd linger, Chromium/Chrome, and X11/Xvfb utilities for desktop) until `probe` reports `jobs`, `browser`, and `desktop`.
- Return the host/IP, SSH user, key path, and the VM's `ssh-ed25519` public key & SHA256 fingerprint for **Settings → Remote VMs**.
