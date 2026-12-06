Name:           bdm
Version:        0.1.3
Release:        1%{?dist}
Summary:        Best Display Manager (GTK4/Wayland/X11 with Lua plugins)
License:        GPL-3.0-or-later
URL:            https://github.com/chrisfair/bdm
Source0:        https://github.com/chrisfair/bdm/archive/refs/tags/v%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  pkgconf-pkg-config
BuildRequires:  gtk4-devel
BuildRequires:  gtk4-layer-shell-devel
BuildRequires:  pam-devel

Requires:       gtk4
Requires:       gtk4-layer-shell
Requires:       pam
Requires:       systemd

%description
BDM (Best Display Manager) is a privilege-separated Linux display manager
for Wayland and X11 desktops with a GTK4 layer-shell greeter and an
embedded Lua 5.4 plugin engine (defaulting to multi-monitor wscreensavers).

%prep
%autosetup -n bdm-%{version}

%build
cargo build --workspace --release

%check
cargo test --workspace

%install
make install PREFIX=/usr DESTDIR=%{buildroot}

%files
%license LICENSE
%doc README.md
%{_bindir}/bdmd
%{_bindir}/bdm-greeter
%config(noreplace) %{_sysconfdir}/bdm/config.toml
%config(noreplace) %{_sysconfdir}/bdm/greeter-hyprland.conf
%config(noreplace) %{_sysconfdir}/bdm/greeter-hyprland.lua
%config(noreplace) %{_sysconfdir}/pam.d/bdm
%{_unitdir}/bdm.service
%{_sysusersdir}/bdm.conf
%{_tmpfilesdir}/bdm.conf
%{_datadir}/bdm/plugins/wscreensavers.lua
%{_mandir}/man1/bdm-greeter.1*
%{_mandir}/man5/bdm.conf.5*
%{_mandir}/man8/bdmd.8*

%post
%systemd_post bdm.service

%preun
%systemd_preun bdm.service

%postun
%systemd_postun_with_restart bdm.service
