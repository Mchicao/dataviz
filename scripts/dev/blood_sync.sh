set -eu
mirror="$HOME/blood-work/$1"
mkdir -p "$mirror"
staging=$(mktemp -d "$mirror/incoming.XXXXXX")
trap 'rm -r "$staging"' EXIT
tar -xf - -C "$staging"
rsync -rc --delete --exclude .blood "$staging"/* "$mirror/"
