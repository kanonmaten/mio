#!/usr/bin/env bash
# Moves Mio's Pianissimo service to the newest model revision on Hugging Face (branch main).
# Runs nightly as root from mio-pianissimo-update.timer, or by hand: sudo ./update-model.sh
# If the new revision does not become ready within 5 minutes, the previous one is restored.
# --nightly (the timer) leaves a revision alone that already failed here; by hand it is tried again.
set -euo pipefail

[[ $EUID -eq 0 ]] || exec sudo "$0" "$@"
app_dir=/opt/mio-transcription
state_dir=/var/lib/mio-transcription
config=/etc/mio-transcription.conf
python="$app_dir/.venv/bin/python"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

as_service() {
    # The service account owns the model cache; cwd must be readable for it.
    (cd "$app_dir" && runuser -u mio-transcription -- env HF_HOME="$state_dir/models" \
        HF_HUB_DISABLE_TELEMETRY=1 "$python" "$@")
}
# One run at a time: the timer and "Uppdatera nu" would otherwise undo each other's revision. The
# second one waits and then reads what the first one left.
exec 9>"$app_dir/update.lock"
flock 9

# The revision to go back to while a new one is being tried. It survives a reboot in the middle, so
# the next run can tell a tried revision from one that became ready.
trying="$app_dir/update-from"
rejected="$app_dir/update-rejected"
set_revision() { sed -i "s/^MIO_MODEL_REVISION=.*/MIO_MODEL_REVISION=$1/" "$config"; }

model_id="$(sed -n 's/^MIO_MODEL_ID=//p' "$config")"
current="$(sed -n 's/^MIO_MODEL_REVISION=//p' "$config")"

if [[ -f $trying ]]; then
    previous="$(<"$trying")"
    if [[ $previous =~ ^[a-f0-9]{40}$ && $previous != "$current" ]] \
        && ! MIO_EXPECT_REVISION="$current" "$script_dir/check.sh" --wait; then
        echo "Förra uppdateringen avbröts innan ${current:0:12} blev redo. Återgår till ${previous:0:12}." >&2
        set_revision "$previous"
        current="$previous"
        systemctl restart mio-transcription.service
        "$script_dir/check.sh" --wait || true
    fi
    rm -f "$trying"
fi

latest="$(as_service - "$model_id" <<'PY'
import sys
from huggingface_hub import HfApi
print(HfApi().model_info(sys.argv[1], revision="main").sha)
PY
)"
[[ $latest =~ ^[a-f0-9]{40}$ ]] || { echo "Kunde inte läsa senaste revisionen av $model_id." >&2; exit 1; }

if [[ $latest == "$current" ]]; then
    echo "$model_id är redan senaste version (${current:0:12})."
    exit 0
fi

if [[ ${1:-} == --nightly && -f $rejected && $(<"$rejected") == "$latest" ]]; then
    echo "${latest:0:12} blev inte redo förra gången. Behåller ${current:0:12} tills en nyare version finns."
    exit 0
fi

echo "Ny version av $model_id: ${current:0:12} → ${latest:0:12}. Hämtar…"
as_service - "$model_id" "$latest" <<'PY'
import sys
from huggingface_hub import snapshot_download
snapshot_download(repo_id=sys.argv[1], revision=sys.argv[2], allow_patterns=["*.nemo"])
PY

# Any stop before the new revision is ready goes back, also a failed restart or a stopped script.
go_back() {
    echo "Den nya versionen blev inte redo. Återgår till ${current:0:12}." >&2
    set_revision "$current"
    rm -f "$trying"
    systemctl restart mio-transcription.service || true
    # The new revision is to blame only when the old one starts again. A driver that stops both is
    # no reason to skip it the next night.
    if MIO_EXPECT_REVISION="$current" "$script_dir/check.sh" --wait && [[ -n $not_ready ]]; then
        printf '%s\n' "$latest" >"$rejected"
    fi
}
not_ready=""
printf '%s\n' "$current" >"$trying"
trap go_back EXIT
set_revision "$latest"
systemctl restart mio-transcription.service
if MIO_EXPECT_REVISION="$latest" "$script_dir/check.sh" --wait; then
    trap - EXIT
    rm -f "$trying" "$rejected"
    # Keep only the active Pianissimo revision (about 2.5 GB each). Other repos in
    # the cache, such as the pinned speaker model, are left untouched.
    as_service - "$model_id" "$latest" <<'PY'
import sys
from huggingface_hub import scan_cache_dir
info = scan_cache_dir()
old = [rev.commit_hash for repo in info.repos if repo.repo_id == sys.argv[1]
       for rev in repo.revisions if rev.commit_hash != sys.argv[2]]
if old:
    info.delete_revisions(*old).execute()
PY
    echo "Uppdaterad till ${latest:0:12}."
else
    not_ready=1
    exit 1
fi
