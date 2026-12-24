# Enclave vendoring contract (agent_core side)

Enclave consumes this repository as a **git submodule** at
`enclave/third_party/agent_core`: the superproject gitlink pin
(mode-160000 commit in the Enclave tree) is the record of which
`agent_core` commit Enclave uses. This repo (`agent_core`) is the
source of truth; the Enclave tree carries a read-only mirror so the
Android build can compile without a second checkout. Snapshot
consumption is still supported: a synced copy carrying the record
file below in place of the gitlink pin. The record file is not a
fork and not a source of truth either way.

## The record file (snapshot mode)

Every re-vendor writes exactly one file at the root of the vendored copy:

`enclave/third_party/agent_core/.agent_core-source-sha`

Format: a single line containing the full 40-hex-char `agent_core` commit
SHA the snapshot was taken from, terminated by a newline. No other content.
Example:

```text
3b5c8df36078546948d27409c4467f3bec60c90b
```

Template for a re-vendor step (run inside the Enclave checkout):

```bash
# From the agent_core checkout at the commit being vendored:
SRC_SHA="$(git -C /path/to/agent_core rev-parse HEAD)"
# After syncing the tree (rsync/git-archive, excluding .git):
printf '%s\n' "$SRC_SHA" > third_party/agent_core/.agent_core-source-sha
git add third_party/agent_core
```

## Re-vendor procedure — snapshot mode (run on the Enclave side)

For submodule consumption the Enclave-side step is to bump the
gitlink pin to the chosen commit and commit that in Enclave; no
record file is written.

1. Pick the `agent_core` commit to vendor (normally the tip of the `agent_core`
   release or stack being consumed).
2. Sync the vendored tree from that commit, excluding `.git/` (e.g.
   `git -C /path/to/agent_core archive <sha> | tar -x -C third_party/agent_core`).
3. Write `.agent_core-source-sha` as above with that exact SHA.
4. Commit both the tree and the record file together in the Enclave repo.

The re-vendor itself plus any drift-closing work that needs the Enclave repo
belongs to ENC-294 / Sean — **do not** do it from this repo.

## Freshness check (runnable from this repo)

`scripts/check-vendored-freshness.sh` compares the recorded SHA in a given
Enclave checkout against an expected `agent_core` SHA (default: this repo's
`HEAD`). The record file wins when present (snapshot mode). When it is
absent, the script falls back to submodule mode: it reads the gitlink
pin with `git -C <checkout> ls-tree HEAD third_party/agent_core` and
parses the mode-160000 commit SHA — the Enclave reality. When neither
source exists it fails with `MISSING:` and names both fix routes (write
the record file, or bump the submodule pin):

```bash
# Default Enclave checkout location: ../enclave
./scripts/check-vendored-freshness.sh
# Explicit path, or via env:
./scripts/check-vendored-freshness.sh /path/to/enclave
ENCLAVE_CHECKOUT=/path/to/enclave ./scripts/check-vendored-freshness.sh
# Check against a specific SHA instead of HEAD:
./scripts/check-vendored-freshness.sh --expected-sha <40-hex> /path/to/enclave
```

Exit 0 with `FRESH: ...` on match. Exit 1 with `STALE: ...` / `MISSING: ...`
on mismatch, missing record, or missing vendored tree — the message
names the source (record file or submodule gitlink pin), the recorded
and expected SHAs, and the fix (re-vendor/write the record file, or
bump the submodule pin).

## CI

`check-vendored-freshness.sh --self-test` simulates vendored copies in a temp
dir (snapshot mode and submodule mode, the latter with a temp git repo
carrying a gitlink pin and no record file): it verifies the script passes
with the correct SHA and fails loudly with a staled SHA in both modes.
The `vendoring-self-test` CI job runs that mode, so it needs no
Enclave checkout. A real Enclave-side check (run the script with the Enclave
checkout present after each re-vendor, failing the build on `STALE`) is
documented here for Sean/ENC-294 rather than added to this repo's CI, because
this repo's CI has no Enclave checkout.
