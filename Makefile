PREFIX ?= /usr/local
SYSCONFDIR ?= /etc
DESTDIR ?=
VERSION := $(shell grep -m1 '^version = ' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')

.PHONY: all build release test coverage preview install deb rpm tarball clean

all: build

build:
	cargo build --workspace

release:
	cargo build --workspace --release

test:
	cargo test --workspace

coverage:
	bash scripts/run-coverage.sh 80

preview:
	cargo run -p bdm-greeter -- --preview --plugin-dir ./plugins --config ./config/config.lua

install: release
	install -Dm755 target/release/bdmd "$(DESTDIR)$(PREFIX)/bin/bdmd"
	install -Dm755 target/release/bdm-greeter "$(DESTDIR)$(PREFIX)/bin/bdm-greeter"
	install -Dm644 config/config.lua "$(DESTDIR)$(SYSCONFDIR)/bdm/config.lua"
	sed 's|/usr/local/bin|$(PREFIX)/bin|g' config/greeter-hyprland.conf > /tmp/bdm-greeter-hyprland.conf
	install -Dm644 /tmp/bdm-greeter-hyprland.conf "$(DESTDIR)$(SYSCONFDIR)/bdm/greeter-hyprland.conf"
	rm -f /tmp/bdm-greeter-hyprland.conf
	sed 's|/usr/local/bin|$(PREFIX)/bin|g' config/greeter-hyprland.lua > /tmp/bdm-greeter-hyprland.lua
	install -Dm644 /tmp/bdm-greeter-hyprland.lua "$(DESTDIR)$(SYSCONFDIR)/bdm/greeter-hyprland.lua"
	rm -f /tmp/bdm-greeter-hyprland.lua
	install -Dm644 config/bdm.pam "$(DESTDIR)$(SYSCONFDIR)/pam.d/bdm"
	sed 's|/usr/local/bin|$(PREFIX)/bin|g' systemd/bdm.service > /tmp/bdm.service
	install -Dm644 /tmp/bdm.service "$(DESTDIR)/usr/lib/systemd/system/bdm.service"
	rm -f /tmp/bdm.service
	install -Dm644 systemd/bdm-sysusers.conf "$(DESTDIR)/usr/lib/sysusers.d/bdm.conf"
	install -Dm644 systemd/bdm-tmpfiles.conf "$(DESTDIR)/usr/lib/tmpfiles.d/bdm.conf"
	install -Dm644 plugins/wscreensavers.lua "$(DESTDIR)/usr/share/bdm/plugins/wscreensavers.lua"
	install -Dm644 man/bdm-greeter.1 "$(DESTDIR)$(PREFIX)/share/man/man1/bdm-greeter.1"
	install -Dm644 man/bdm.conf.5 "$(DESTDIR)$(PREFIX)/share/man/man5/bdm.conf.5"
	install -Dm644 man/bdmd.8 "$(DESTDIR)$(PREFIX)/share/man/man8/bdmd.8"

deb:
	bash packaging/deb/build-deb.sh

rpm:
	@command -v rpmbuild >/dev/null 2>&1 || { echo "rpmbuild not installed (run on Fedora/openSUSE or install rpm-tools)"; exit 1; }
	mkdir -p dist/rpmbuild/{BUILD,RPMS,SOURCES,SPECS,SRPMS}
	tar --exclude='.git' --exclude='target' --exclude='dist' --transform="s,^\.,bdm-$(VERSION)," -czf "dist/rpmbuild/SOURCES/v$(VERSION).tar.gz" .
	rpmbuild --define "_topdir $(CURDIR)/dist/rpmbuild" -bb packaging/rpm/bdm.spec
	cp dist/rpmbuild/RPMS/*/*.rpm dist/

tarball: release
	mkdir -p dist
	tar --transform='s,^,bdm-$(VERSION)-linux-x86_64/,' -czf "dist/bdm-$(VERSION)-linux-x86_64.tar.gz" \
		target/release/bdmd target/release/bdm-greeter \
		config/ systemd/ plugins/ man/ LICENSE README.md Makefile

clean:
	cargo clean
	rm -rf dist
