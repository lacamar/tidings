Name:           tidings
Version:        0.4.10
Release:        1%{?dist}
Summary:        Feed reader for Linux

License:        AGPL-3.0-only
URL:            https://github.com/lacamar/%{name}
Source0:        %{name}-%{version}.tar.gz
Source1:        %{name}-%{version}-vendor.tar.gz

%global debug_package %{nil}

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc-c++
BuildRequires:  qt6-qtbase-devel
BuildRequires:  qt6-qtdeclarative-devel
BuildRequires:  qt6-qtwebengine-devel
BuildRequires:  desktop-file-utils
BuildRequires:  systemd-rpm-macros
Requires:       qt6-qtdeclarative
Requires:       qt6-qtwebengine

%description
RSS and Atom reader built with Qt Quick.

%prep
%autosetup -a1
mkdir -p .cargo
printf '[source.crates-io]\nreplace-with = "vendored-sources"\n\n[source.vendored-sources]\ndirectory = "vendor"\n' > .cargo/config.toml

%build
cargo build --release --offline --locked

%install
install -Dm755 target/release/%{name} %{buildroot}%{_bindir}/%{name}
install -Dm644 tidings.service %{buildroot}%{_userunitdir}/tidings.service
desktop-file-install --dir=%{buildroot}%{_datadir}/applications dev.lacamar.Tidings.desktop

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/dev.lacamar.Tidings.desktop
cargo test --release --offline --locked

%files
%license LICENSE
%{_bindir}/%{name}
%{_datadir}/applications/dev.lacamar.Tidings.desktop
%{_userunitdir}/tidings.service

%post
%systemd_user_post tidings.service

%preun
%systemd_user_preun tidings.service

%changelog
* Sat Dec 26 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.10-1
- Cap feed and blocklist downloads at 20 MB in request()
- larger bodies fail, cached lists stay, pages are still cut at their own limits. Follow-up tidings-01

* Sat Dec 26 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.9-1
- Keep read undated items while their feed lists them
- prune them 60 days after the last listing

* Fri Dec 25 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.8-1
- Update cc to 1.16.0 and ureq to 3.6.0
- add direct rustls dependency with ring as the only TLS backend, plus a TLS handshake test

* Fri Dec 25 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.7-1
- Updated 9 of 10 listed crates in Cargo.lock (ammonia 4.2.7, rustix 1.1.7, uuid 1.30.0, siphasher 1.0
- owner decision in tidings-n5z. js-sys adds a tokio lock entry that is not built on this target. wind

* Wed Dec 23 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.6-1
- 17 of 18 semver-compatible updates committed in Cargo.lock
- lint and 57 tests pass. ureq is held at 3.5.2 on purpose: 3.6.0 either adds aws-lc-rs, aws-lc-sys, c
- a ready ring patch is in be0f90f

* Sat Dec 19 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.5-1
- Fix overlapping article rows
- Fix half-faded rows
- Remove blank line in untitled posts

* Wed Dec 16 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.4-1
- Replaced mediatype-typed closure with is_html(&str), dropped mediatype from Cargo.toml, added xhtml 

* Fri Dec 11 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.3-1
- Updated 13 crates in Cargo.lock
- ureq held at 3.5.2 (3.6.0 forces aws-lc-rs)
- no new deps
- windows-sys 0.61.2 and unicode-width 0.2.3 kept by reverting cargo's unrelated hunks
- r-efi 7.2.0 required by getrandom 0.4.4

* Fri Dec 11 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.2-1
- Show feed image in reader
- No "Untitled" for title-less posts

* Mon Dec 07 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.1-1
- cargo update of semver-compatible deps (ammonia 4.2.6, clap 4.6.10, rustls 0.23.48, regex 1.13.2, et
- ureq held at 3.5.2 because 3.6.0 adds aws-lc-rs
- just lint and just test pass

* Mon Dec 07 2026 Lachlan Marie <lchlnm@pm.me> - 0.4.0-1
- Dup check now matches only items from other feeds
- same-feed dup marks cleared on open
- tests added
- Feed health dialog: per-feed error, last article, last check, sorted by error then staleness
- 304 replies now update the check time
- Replaced four json!-then-match-into-Map round-trips in src/backend.rs with a row() helper and direct
- added palette_base test
- Feeds can now be made from pages with no RSS: same-site article links become entries, the feed URL g
- submit catches job panics via guarded() and always calls done with Err
- iconing cleared on icon error
- Store only http/https item link, image, media and feed site
- clear non-web URLs on open
- follow-up tidings-70y filed
- FreshRSS Google Reader API sync: config file credentials, pull subscriptions, two-way read/starred w
- follow-ups tidings-83h, tidings-0pw, tidings-i6z
- Blocklist keeps the cached file when a refresh fails
- downloads are written atomically
- empty and non-2xx bodies are rejected
- Read-later queue: Ctrl+L / 'Read Later…' saves any web link (title, body, image) as a starred item w
- one item per link, an existing feed item with the same link gets starred
- list and reader show items with no feed
- unread counts include them

* Mon Dec 07 2026 Lachlan Marie <lchlnm@pm.me> - 0.3.6-1
- Keep article text around long quotes (Phoronix)

* Fri Dec 04 2026 Lachlan Marie <lchlnm@pm.me> - 0.3.5-1
- Extract <br>-separated articles (Phoronix)

* Tue Dec 01 2026 Lachlan Marie <lchlnm@pm.me> - 0.3.4-1
- Merged FeedListModel/ItemListModel into one RowModel with per-instance role keys
- dropped list_model macro
- net -52 lines
- Replaced fancy-regex lookbehind in mute_rule with regex crate edge groups
- removed dependency and unwrap_or calls
- extended test

* Sat Nov 28 2026 Lachlan Marie <lchlnm@pm.me> - 0.3.3-1
- Render path sanitizes tagged bodies via as_html (covers text/plain feeds, existing DB rows, and sour
- tests added

* Mon Nov 16 2026 lacamar <lchlnm@pm.me> - 0.3.2-1
- Shorter notification body: feed names, no title list

* Thu Nov 12 2026 lacamar <lchlnm@pm.me> - 0.3.1-1
- Fix startup failure from duplicate bg property

* Thu Nov 12 2026 lacamar <lchlnm@pm.me> - 0.3.0-1
- Rewrite in Rust (cxx-qt)
- Drop Python dependencies
- Smooth wheel scrolling, faster touchpad scrolling with fling
- Keep audio/video playing in background with mini player

* Thu Nov 12 2026 lacamar <lchlnm@pm.me> - 0.2.6-1
- Fix overlapping article rows after refresh

* Mon Nov 02 2026 lacamar <lchlnm@pm.me> - 0.2.5-1
- Send notifications as transient
- Ignore close errors for stale notifications

* Fri Oct 30 2026 lacamar <lchlnm@pm.me> - 0.2.4-1
- Reload theme on in-place rewrites

* Mon Oct 26 2026 lacamar <lchlnm@pm.me> - 0.2.3-1
- Lint fixes

* Mon Oct 26 2026 lacamar <lchlnm@pm.me> - 0.2.2-2
- Run all tests in %%check
* Mon Oct 19 2026 lacamar <lchlnm@pm.me> - 0.2.2-1
- Block ads and trackers in web viewer
- Block third-party cookies
- Hide cookie banners
- Send GPC/DNT headers
- Strip tracking params from links
- Save settings on SIGTERM

* Mon Oct 19 2026 lacamar <lchlnm@pm.me> - 0.2.1-1
- Follow system dark mode in web pages
- Add forced dark mode for web pages

* Mon Oct 19 2026 lacamar <lchlnm@pm.me> - 0.2.0-1
- Hide duplicate stories across feeds
- Mute filters
- Calm mode
- Auto-mark old unread as read

* Mon Oct 19 2026 lacamar <lchlnm@pm.me> - 0.1.3-1
- Custom colour theme from ~/.config/tidings/theme.json
- Translucent window background

* Mon Oct 19 2026 lacamar <lchlnm@pm.me> - 0.1.2-1
- Drop read articles from desktop notification

* Sun Oct 18 2026 lacamar <lchlnm@pm.me> - 0.1.1-1
- Add systemd user service
- Autostart toggle uses the service

* Sat Oct 17 2026 lacamar <lchlnm@pm.me> - 0.1.0-1
- Initial package
