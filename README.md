# tidings

RSS and Atom reader built with Qt Quick.

## Install

    sudo dnf copr enable lacamar/arm64-misc && sudo dnf install tidings

## Usage

    tidings

## FreshRSS sync

Put the API URL (`https://host/api/greader.php`), user and API password, one per line, in `~/.config/tidings/freshrss`.

## Development

    just test
    just lint
    packaging/build-rpm.sh -S --copr lacamar/arm64-misc --copr-wait

## License

- Copyright (C) 2026 lacamar
- GNU Affero General Public License version 3 only (`AGPL-3.0-only`), no warranty, see `LICENSE`
- Versions up to and including 0.4.6 were released under MIT
