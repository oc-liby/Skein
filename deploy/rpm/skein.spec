Name:           skein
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
Skein is a local-native SSH connection manager, terminal workbench, virtual-LAN
node, and P2P service-forwarding desktop product. All client state is owned by
a local daemon reached through authenticated local IPC; no official server is
bundled.

%install
mkdir -p %{buildroot}/usr/bin %{buildroot}/usr/share/applications \
  %{buildroot}/usr/share/icons/hicolor/128x128/apps \
  %{buildroot}/usr/lib/systemd/user %{buildroot}/usr/share/doc/skein
install -m 0755 @@BIN_DIR@@/skein-gui @@BIN_DIR@@/skein-daemon @@BIN_DIR@@/skein \
  @@BIN_DIR@@/skein-agent @@BIN_DIR@@/skein-server %{buildroot}/usr/bin/
install -m 0644 @@ROOT_DIR@@/deploy/linux/skein.desktop %{buildroot}/usr/share/applications/
install -m 0644 @@ROOT_DIR@@/crates/skein-gui/icons/128x128.png \
  %{buildroot}/usr/share/icons/hicolor/128x128/apps/dev.skein.ssh-manager.png
install -m 0644 @@ROOT_DIR@@/deploy/systemd/skein-daemon-user.service \
  %{buildroot}/usr/lib/systemd/user/skein-daemon.service
install -m 0644 @@ROOT_DIR@@/README.md @@ROOT_DIR@@/THIRD_PARTY_LICENSES.md \
  %{buildroot}/usr/share/doc/skein/

%files
/usr/bin/skein-gui
/usr/bin/skein-daemon
/usr/bin/skein
/usr/bin/skein-agent
/usr/bin/skein-server
/usr/share/applications/skein.desktop
/usr/share/icons/hicolor/128x128/apps/dev.skein.ssh-manager.png
/usr/lib/systemd/user/skein-daemon.service
/usr/share/doc/skein/README.md
/usr/share/doc/skein/THIRD_PARTY_LICENSES.md
