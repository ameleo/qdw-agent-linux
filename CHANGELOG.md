# Changelog

This file lists the changes in each release. The builds are available on the
[releases page](https://github.com/ameleo/qdw-agent-linux/releases).

## 0.9.0 — 2026-12-15

The agent now serves the clipboard and the user's consent only, as the Windows agent 0.9.0: the
client printers come over usb-redir as IPP over USB printers, and the file transfer and the
desktop effects are gone. Installing it removes what earlier versions made for them.

- **Client printers removed:** the agent no longer serves `Printer1`, no longer makes CUPS queues
  and no longer has a CUPS backend: the host now shows client printers to the guest as IPP over
  USB printers over usb-redir, which CUPS drives itself. The package no longer requires CUPS or
  Ghostscript. Installing this version deletes the queues and the backend of earlier versions.
- **File transfer removed** (`FileTransfer1`): no host sends files to Downloads that way; files
  go through the clipboard (`FileClipboard1`).
- **Desktop effects removed** (`Display1`): no host turns off the wallpaper, font smoothing or
  animations any more. When an earlier version turned one off, the session agent gives the
  user's own setting back at its start; installing this version deletes the host's choice kept
  in `/var/lib/ameleo-display-agent`.
- **Protocol 0.8.0:** [qdw-agent-protocol](https://github.com/ameleo/qdw-agent-protocol) 0.8.0,
  which removes `Printer1`, `FileTransfer1` and `Display1`. The agent now serves the clipboard,
  the file clipboard and the user's consent, as the Windows agent 0.9.0 does.
- The quick-xml and zip dependencies go with the printers.

## 0.7.0 — 2026-12-10

The agent no longer moves the pointer: the host places it with QEMU's own tablet. The version
follows the Windows agent 0.7.0, which made the same change.

- **Mouse removed:** the agent no longer serves `Mouse1` nor creates a uinput pointer: the
  pointer goes through QEMU's own input devices. The session agent no longer sends the monitor
  layout to the daemon, and the agent no longer loads the `uinput` module. The evdev and drm
  dependencies go with it.
- **Protocol 0.7.0:** [qdw-agent-protocol](https://github.com/ameleo/qdw-agent-protocol) 0.7.0,
  without `Camera1`, `Drive1` and `Mouse1`.
- **Fedora 44 and 45:** each release has its RPMs for both.

## 0.3.0 — 2026-12-09

The client cameras and drives leave the agent: cameras now come through QEMU USB, and drives are
dropped as too risky. The repository is renamed qdw-agent-linux.

- **Renamed:** the repository is renamed `qdw-agent-linux` and the crate `qdw-agent`. The
  D-Bus contract comes from [qdw-agent-protocol](https://github.com/ameleo/qdw-agent-protocol)
  0.4.1, the renamed ameleo-display-protocol. What is installed keeps its names: the program
  `ameleo-display-agent`, its package, its systemd units, its udev rules and its GNOME Shell
  extension.
- **Client cameras and drives removed:** the agent no longer serves `Camera1` and `Drive1`. A
  client camera now reaches the guest as a QEMU USB device, which every app sees as a real
  camera, without a virtual camera in the session. Client drives are dropped: giving the guest
  the client's file systems was too great a risk. The PipeWire and OpenH264 dependencies and the
  decoder's sandbox go with them; FUSE stays for host files pasted in the guest.
- **Dependencies:** fuser 0.19, quick-xml 0.41 and drm 0.15.

## 0.2.0 — 2026-12-05

This release follows the Windows agent 0.4.2: protocol 0.4.0, the user's consent before someone
else views or controls the session, and a sandbox for the client cameras' decoder.

- **Protocol 0.4.0:** the agent moves to zbus 6 and ameleo-display-protocol 0.4.0, as the
  Windows agent did.
- **Client gone:** `Agent1.Reset` now returns only once the session agents dropped the host
  session's state, and it locks the user's session even if it already seemed locked, so that a
  stale state never leaves the session open behind a client that went away. `Agent1` calls are
  handled one at a time, so no call overtakes a reset.
- **Consent:** before someone else watches the session or takes control of it, the user in front
  of the screen is asked, with a notification that defaults to no; while it lasts, a
  notification says who sees or controls the session, with a way to stop it, and a border runs
  around the screens (`fr.ameleo.Agent.Consent1`). The GNOME Shell extension draws the border
  on GNOME, and now accepts GNOME 50.
- **Camera decoder sandbox:** the H.264 stream of each client camera is decoded in its own
  child process, which locks itself down before it reads the stream (Landlock, seccomp, no new
  privileges, resource limits). The agent checks what it sends back, and replaces a decoder
  that crashes or takes more than 2 seconds for a frame.

## 0.1.0 — 2026-11-15

The first release: a Linux guest agent for QEMU `-display dbus`, written in Rust, which replaces
spice-vdagent and implements
[ameleo-display-protocol](https://github.com/ameleo/ameleo-display-protocol) 0.1.0. It talks to
the host over one virtio-serial port, with a peer-to-peer D-Bus session and one versioned D-Bus
interface per feature. A system daemon owns the port and the pointer; a session agent in each
Wayland session (GNOME, Plasma or wlroots) handles the user's desktop.

- **Mouse:** absolute positioning on several monitors, with HiDPI and fractional scaling, five
  buttons, both wheels and high resolution scrolling.
- **Clipboard:** text and images (PNG and BMP), in both directions. On GNOME, the clipboard goes
  through the agent's GNOME Shell extension.
- **File clipboard:** files and folders in both directions, in the MS-RDPECLIP format. Host
  files are read on demand through a FUSE file system, so nothing is copied in advance.
- **Client cameras:** shown as PipeWire cameras of the user's session, with the client's
  controls (brightness, focus, zoom...); the agent decodes the H.264 stream in the guest with
  the system's OpenH264 library.
- **Client drives:** mounted with FUSE in `~/client-drives`; every file operation goes to the
  client as it happens.
- **Client printers:** CUPS queues with the client driver's options; jobs go to the client
  as OpenXPS, made with Ghostscript, with their PrintTicket.
- **File transfer:** files sent from the client are saved in Downloads.
- **Display effects:** wallpaper, font smoothing and animations can be turned off on request, on
  GNOME and Plasma, and are restored afterwards.

The release has an RPM for Fedora, which installs the agent with its systemd services, the udev
rule that starts the daemon when the agent port appears, and the CUPS backend; `make deploy`
installs the same from the sources.
