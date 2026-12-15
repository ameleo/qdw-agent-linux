# The ameleo display agent for Fedora. `make rpm` builds it from the Git tree; the release
# workflow builds it for each tag. The build fetches the crates with cargo (Cargo.lock), so
# it needs the network.

# A Rust release build has no debug information to split.
%global debug_package %{nil}

Name:           ameleo-display-agent
Version:        0.9.0
Release:        1%{?dist}
Summary:        Guest agent for QEMU -display dbus (ameleo display protocol)
License:        GPL-3.0-only
URL:            https://github.com/ameleo/qdw-agent-linux
Source0:        %{name}-%{version}.tar.gz
ExclusiveArch:  x86_64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  make
BuildRequires:  systemd-rpm-macros

# File clipboard: host files pasted in the guest.
Requires:       fuse3
%{?systemd_requires}

%description
The Linux guest agent of QEMU's -display dbus: it replaces spice-vdagent and implements the
ameleo display protocol over the virtio-serial port fr.ameleo.agent.0. A system daemon owns the
port; a session agent in each Wayland session (GNOME, Plasma, wlroots) handles the clipboard,
files copied both ways and the user's consent.

%prep
%autosetup

%build
make

%install
%make_install PREFIX=%{_prefix}

%post
%systemd_post ameleo-display-agent.service
# Up to 0.7 the agent made CUPS queues for the client printers, and kept the
# desktop effects chosen by the host: they go.
if command -v lpstat >/dev/null 2>&1; then
    LC_ALL=C lpstat -v 2>/dev/null | sed -n 's/^device for \(.*\): ameleo:.*/\1/p' |
        while read -r q; do lpadmin -x "$q" >/dev/null 2>&1 || :; done
fi
rm -rf /var/lib/ameleo-display-agent
if [ $1 -eq 1 ]; then
    # Every graphical session starts the session agent.
    systemctl --global enable ameleo-display-agent-session.service >/dev/null 2>&1 || :
    # A daemon installed before (make deploy) runs the new binary.
    systemctl try-restart ameleo-display-agent.service >/dev/null 2>&1 || :
fi
# The daemon starts when the agent port appears (udev), or restarts on the new binary.
udevadm control --reload >/dev/null 2>&1 || :
udevadm trigger --action=add --subsystem-match=virtio-ports >/dev/null 2>&1 || :

%preun
%systemd_preun ameleo-display-agent.service
if [ $1 -eq 0 ]; then
    systemctl --global disable ameleo-display-agent-session.service >/dev/null 2>&1 || :
fi

%postun
%systemd_postun_with_restart ameleo-display-agent.service
udevadm control --reload >/dev/null 2>&1 || :

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/ameleo-display-agent
%{_unitdir}/ameleo-display-agent.service
%{_userunitdir}/ameleo-display-agent-session.service
%{_udevrulesdir}/60-ameleo-display-agent.rules
%{_datadir}/gnome-shell/extensions/ameleo-display-agent@ameleo.fr/

%changelog
* Tue Dec 15 2026 Mickael Bourneuf - 0.9.0-1
- Client printers, file transfer and desktop effects removed; protocol 0.8.0.
- Removes the CUPS queues and backend of earlier versions.

* Thu Dec 10 2026 Mickael Bourneuf - 0.7.0-1
- Mouse removed: the host places the pointer with QEMU's tablet.
- Protocol 0.7.0.

* Wed Dec 09 2026 Mickael Bourneuf - 0.3.0-1
- Client cameras and drives removed: cameras come through QEMU USB.
- No more PipeWire or OpenH264 dependency.

* Sat Dec 05 2026 Mickael Bourneuf - 0.2.0-1
- Protocol 0.4.0 (zbus 6); Reset locks the session.
- The user's consent before someone views or controls the session.
- The client cameras' decoder in a sandboxed process.

* Sun Nov 15 2026 Mickael Bourneuf - 0.1.0-1
- First release.
