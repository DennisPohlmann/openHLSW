#!/bin/sh
# Builds the signed APT and DNF repositories that GitHub Pages serves at
# https://dennispohlmann.github.io/openHLSW/ (.github/workflows/package-repo.yml).
#
#   tools/build-package-repo.sh <dir with the .deb and .rpm files> <output dir>
#
# The .rpm files must already be signed (rpmsign). Environment: GPG_KEY_ID (fingerprint
# of the signing key) and GPG_PASSPHRASE_FILE (file with its passphrase).
# Needs dpkg-deb, apt-ftparchive (apt-utils), rpm, createrepo_c and gpg.
#
# Output:
#   apt/dists/stable/{Release,InRelease,Release.gpg}, apt/dists/stable/main/binary-<arch>/
#   apt/pool/main/*.deb
#   rpm/<arch>/*.rpm with rpm/<arch>/repodata/ (repomd.xml signed as repomd.xml.asc)
#   openhlsw-archive-keyring.asc (the public key)
set -eu

in=$(cd "$1" && pwd)
mkdir -p "$2"
out=$(cd "$2" && pwd)
: "${GPG_KEY_ID:?}" "${GPG_PASSPHRASE_FILE:?}"

sign() {
    gpg --batch --yes --pinentry-mode loopback --passphrase-file "$GPG_PASSPHRASE_FILE" \
        --local-user "$GPG_KEY_ID" --digest-algo SHA512 "$@"
}

# APT
mkdir -p "$out/apt/pool/main"
cp "$in"/*.deb "$out/apt/pool/main/"
cd "$out/apt"
archs=$(for f in pool/main/*.deb; do dpkg-deb --field "$f" Architecture; done | sort -u | tr '\n' ' ')
for a in $archs; do
    d=dists/stable/main/binary-$a
    mkdir -p "$d"
    apt-ftparchive --arch "$a" packages pool > "$d/Packages"
    gzip -9nkf "$d/Packages"
done
apt-ftparchive \
    -o APT::FTPArchive::Release::Origin=openHLSW \
    -o APT::FTPArchive::Release::Label=openHLSW \
    -o APT::FTPArchive::Release::Suite=stable \
    -o APT::FTPArchive::Release::Codename=stable \
    -o "APT::FTPArchive::Release::Architectures=${archs% }" \
    -o APT::FTPArchive::Release::Components=main \
    -o "APT::FTPArchive::Release::Description=openHLSW packages" \
    release dists/stable > "$out/Release.tmp"
mv "$out/Release.tmp" dists/stable/Release
sign --clearsign --output dists/stable/InRelease dists/stable/Release
sign --detach-sign --output dists/stable/Release.gpg dists/stable/Release

# DNF / YUM: one repository per architecture ($basearch in openhlsw.repo)
for f in "$in"/*.rpm; do
    a=$(rpm -qp --nosignature --queryformat '%{ARCH}' "$f")
    mkdir -p "$out/rpm/$a"
    cp "$f" "$out/rpm/$a/"
done
for d in "$out"/rpm/*/; do
    createrepo_c --quiet "$d"
    sign --armor --detach-sign --output "${d}repodata/repomd.xml.asc" "${d}repodata/repomd.xml"
done

gpg --armor --export "$GPG_KEY_ID" > "$out/openhlsw-archive-keyring.asc"
