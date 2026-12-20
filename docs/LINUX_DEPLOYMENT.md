# Kageha on a Linux server

The Linux x64 bundle can run in the foreground with `./start` or as a single-owner service. “This host” in the chat picker refers to the server running Kageha. SSH Remote selects a separate Linux or macOS host over OpenSSH.

## Install the service

Create a dedicated `kageha` system user and group with home `/var/lib/kageha`. Install `bubblewrap` for sandboxed shell execution (on Ubuntu 24.04+, allow `bwrap` unprivileged user namespaces via AppArmor or `kernel.apparmor_restrict_unprivileged_userns=0`, and verify with `./start doctor`). Extract the matching release under `/opt/kageha/releases/<version>` and make `/opt/kageha/current` point to that directory. Keep the bundle and service unit owned by the administrator. Install `share/kageha/linux/kageha.service` under `/etc/systemd/system/` and run `sudo systemctl daemon-reload`, then `sudo systemctl enable --now kageha`.

The launcher binds the WebUI to `127.0.0.1:8788`. Put `share/kageha/linux/kageha.nginx.conf` in nginx's `http` configuration, substitute the hostname and certificate paths, and run `sudo nginx -t` before reloading the proxy. Configure your model in Settings after signing in. Retrieve the initial sign-in token on the server with `sudo -u kageha env KAGEHA_DATA_DIR=/var/lib/kageha /opt/kageha/current/start token`. Keep the backend port and browser services private.

## Connect an SSH destination

Give the service account access to its own SSH client key or configured SSH agent. The identity path in Settings refers to a file on the Kageha server. Obtain the SSH server's **host public key** from its administrator and enter it in **Settings → Remote VMs**. The connection test shows the fingerprint, host OS, and workspace access. Existing verified host entries can continue using the instance's `state/ssh_known_hosts` file. Edit a trust pin only after deactivating that host in its chats and verifying the replacement key with the administrator.

Use SSH Remote for shell work in the configured persistent workspace. The agent can verify files in place or retrieve them as chat artifacts. Download a file from the chat when you need a copy outside the SSH workspace.

## Enable a Linux browser or desktop

Use a dedicated unprivileged Linux account. Install a Chromium-compatible browser with its namespace sandbox, `curl`, and `socat`. For the full desktop, also install `xvfb`, `xauth`, `openbox`, `xdotool`, `scrot`, `xterm`, and `mcookie` from `util-linux`. Enable the account's systemd user manager with `sudo loginctl enable-linger <account>`. Run `kageha-linux-session probe` as that account to confirm readiness.

- **On the Kageha host**, set `KAGEHA_LINUX_BROWSER=headless` or `KAGEHA_LINUX_BROWSER=desktop` in `/etc/kageha/kageha.env`. The release launcher finds its bundled helper. Set `KAGEHA_LINUX_CHROMIUM` to the browser executable if it is named something other than `chromium`, then restart Kageha.
- **On a separate SSH host**, install `bin/kageha-linux-session` (or `share/kageha/linux/kageha-linux-session`) to `/usr/local/bin/kageha-linux-session` as an administrator. It auto-detects `chromium`, `chromium-browser`, `google-chrome-stable`, or `google-chrome` (or set `KAGEHA_LINUX_CHROMIUM`). Add the VM in **Settings → Remote VMs** (click **Fetch key** to inspect and pin its `ssh-ed25519` fingerprint), enable Remote desktop, Remote browser, or Background jobs, run **Test**, and select the VM from the thread header. Desktop starts its own X11 display and Chromium profile; background jobs remain available on headless servers.

Start the selected Linux desktop from the Computer panel or let the agent start it by opening the browser or observing the display. The session helper relays Chromium and desktop data without opening a public listener. Chrome follows the ordinary download path under the selected workspace's `outputs` folder. Managed SSH jobs can be queried after Kageha or the WebUI disconnects. A host reboot interrupts jobs still in progress.

## Enable native X11 desktop control, HUD overlays, and Live mode

From an Xorg desktop session, `./start` automatically detects `DISPLAY`, enables `KAGEHA_COMPUTER_NATIVE_X11=1` (set `KAGEHA_COMPUTER_NATIVE_X11=0` to disable), and wires the bundled `kageha-computer` and `kageha-linux-overlay` helpers. Keep `KAGEHA_LINUX_BROWSER` unset or set to `headless` to use the local X11 desktop in place of a dedicated Xvfb desktop. Live Voice + Dual-Brain Canvas works on both desktop and headless/Wayland Linux sessions; for transparent click-through HUD annotations and app-pinned AR visors on X11, run an X11 compositor (such as `picom`, `xfwm4`, or GNOME/KDE compositing) with GTK3 + WebKit2GTK (`libgtk-3-0`, `libwebkit2gtk-4.1-0`).

The Computer panel can preview one X11 window. After approval, the agent can move, click, scroll or drag inside that window without moving your system pointer or switching keyboard focus. Delivery depends on whether the target app accepts window-directed X11 events. Take over the agent's window by using it directly, or pause the agent from the Computer panel. Use a dedicated Xvfb desktop for full keyboard and mouse input.

## Diagnose, upgrade, and restore

On the server, check `systemctl status kageha` and `journalctl -u kageha`. Run the authenticated health check for the default service installation.

```sh
(
  health_token=$(sudo -u kageha env KAGEHA_DATA_DIR=/var/lib/kageha \
    /opt/kageha/current/start token) || exit 1
  printf 'Authorization: Bearer %s\n' "$health_token" |
    curl --fail --silent --show-error --max-time 2 --header @- http://127.0.0.1:8788/health
)
```

Look for `"status":"ready"` in the response. If you changed the service's data directory or port, use those values in the command.

For an upgrade, stop Kageha and back up `/var/lib/kageha` in full, including the vault key, SSH pins, and chat workspaces. Back up any external SSH workspaces separately. Point `/opt/kageha/current` at the new bundle, start the service, and repeat the route checks. To roll back, stop the service, restore the pre-upgrade backup and bundle symlink, then start the service again.

## Qualify a release

Push a `release/` branch or run **Build installable Kageha** in GitHub Actions to build and test candidate archives. The workflow tests the Linux archive through nginx and systemd against the packaged binaries. A `v*` tag also runs live Linux route qualification before drafting a release. To run that qualification manually, select **Qualify Linux** when starting the workflow.

Configure the `linux-qualification` GitHub environment with a dedicated, reachable Ubuntu x64 SSH fixture, its trusted Ed25519 host public key, a writable test workspace, and an approved live model endpoint. Install the candidate's Linux helper and GUI prerequisites on the fixture. Keep the client key and model key in environment secrets. The job records which routes passed for the candidate build.
