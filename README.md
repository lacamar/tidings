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
