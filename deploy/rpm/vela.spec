Name:           vela
Version:        @@VERSION@@
Release:        1%{?dist}
Summary:        Local-first SSH manager, terminal and virtual-LAN workbench
License:        Unspecified
BuildArch:      x86_64
Requires:       webkit2gtk4.1
Requires:       gtk3
Requires:       libappindicator-gtk3
Recommends:     openssh-clients
Recommends:     systemd
Recommends:     iproute

%description
Vela is a local-native SSH connection manager, terminal workbench, virtual-LAN
node, and P2P service-forwarding desktop product. All client state is owned by
a local daemon reached through authenticated local IPC; no official server is
bundled.

%install
mkdir -p %{buildroot}/usr/bin %{buildroot}/usr/share/applications \
  %{buildroot}/usr/share/icons/hicolor/128x128/apps \
  %{buildroot}/usr/lib/systemd/user %{buildroot}/usr/share/doc/vela
install -m 0755 @@BIN_DIR@@/vela-gui @@BIN_DIR@@/vela-daemon @@BIN_DIR@@/vela \
  @@BIN_DIR@@/vela-agent @@BIN_DIR@@/vela-server %{buildroot}/usr/bin/
install -m 0644 @@ROOT_DIR@@/deploy/linux/vela.desktop %{buildroot}/usr/share/applications/
install -m 0644 @@ROOT_DIR@@/crates/vela-gui/icons/128x128.png \
  %{buildroot}/usr/share/icons/hicolor/128x128/apps/dev.vela.ssh-manager.png
install -m 0644 @@ROOT_DIR@@/deploy/systemd/vela-daemon-user.service \
  %{buildroot}/usr/lib/systemd/user/vela-daemon.service
install -m 0644 @@ROOT_DIR@@/README.md @@ROOT_DIR@@/THIRD_PARTY_LICENSES.md \
  %{buildroot}/usr/share/doc/vela/

%files
/usr/bin/vela-gui
/usr/bin/vela-daemon
/usr/bin/vela
/usr/bin/vela-agent
/usr/bin/vela-server
/usr/share/applications/vela.desktop
/usr/share/icons/hicolor/128x128/apps/dev.vela.ssh-manager.png
/usr/lib/systemd/user/vela-daemon.service
/usr/share/doc/vela/README.md
/usr/share/doc/vela/THIRD_PARTY_LICENSES.md
