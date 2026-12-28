#!/usr/bin/env bash
# Assemble a small local launcher. Leave all index data on the HDD.
set -euo pipefail
umask 077
if [[ $# != 5 ]]; then
    echo "Usage: bash scripts/article/package.sh WEB_UI ARTICLE SNAPSHOT MODEL NEW_DESTINATION" >&2
    exit 2
fi
web=$1
article=$2
snapshot=$(realpath -e -- "$3")
model=$4
dest=$5
test -x "$web"
test -x "$article"
test -r "$snapshot/manifest.json"
for file in config.json quorum.json ranker.json; do test -s "$model/$file"; done
# Fail if a previous bundle exists, including a dangling link.
python3 -B "$(dirname -- "$0")/../output_paths.py" "$dest"
mkdir -- "$dest/release" "$dest/model"
install -m 700 -- "$web" "$dest/release/web-ui"
install -m 700 -- "$article" "$dest/release/article"
install -m 600 -- "$model"/{config,quorum,ranker}.json "$dest/model/"
if [[ -f "$model/label.txt" ]]; then install -m 600 -- "$model/label.txt" "$dest/model/"; fi
printf '%s\n' "$snapshot" > "$dest/snapshot.path"
(cd "$snapshot" && sha256sum manifest.json) > "$dest/snapshot.sha256"
cat > "$dest/run" <<'END'
#!/bin/sh
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
cd "$here"
sha256sum --quiet -c SHA256SUMS
IFS= read -r snapshot < snapshot.path
(cd "$snapshot" && sha256sum --quiet -c "$here/snapshot.sha256")
: "${SEARCH_ADDR:=127.0.0.1:0}"
: "${TOKIO_WORKER_THREADS:=2}"
export SEARCH_ADDR TOKIO_WORKER_THREADS MALLOC_ARENA_MAX=2
exec "$here/release/web-ui" --articles "$snapshot" --model "$here/model"
END
chmod 700 "$dest/run"
(cd "$dest" && sha256sum run release/* model/* snapshot.path snapshot.sha256 > SHA256SUMS)
echo "Start with $dest/run"
