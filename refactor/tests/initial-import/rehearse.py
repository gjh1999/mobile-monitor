"""P0 isolated rehearsal. Inputs are the synthetic output of run_git_import.py."""

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path


REPO = Path(__file__).resolve().parents[3]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def git(repo, *args):
    return subprocess.check_output(["git", "-C", str(repo), *args]).decode().strip()


def write_new(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as dest:
        dest.write(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    source = args.fixture / "source-A"
    seed = args.fixture / "seed-B"
    backup = args.fixture / "older-backup"
    args.output.mkdir(parents=True, exist_ok=False)
    other = args.output / "device-B"
    subprocess.run(["git", "-c", "core.autocrlf=false", "clone", "--quiet",
                    "--no-local", str(seed), str(other)], check=True)
    (other / "note.txt").write_bytes(b"B concurrent edit\n")
    (other / "b-only.txt").write_bytes(b"B offline note\n")
    baseline = git(seed, "rev-parse", "HEAD")
    assert git(other, "rev-parse", "HEAD") == baseline
    subprocess.run(["git", "-C", str(source), "merge-base", "--is-ancestor",
                    baseline, "HEAD"], check=True)

    # Scope is deliberately the fixture's tracked paths and its two selected notes.
    paths = set(git(source, "ls-files").splitlines()) | set(git(other, "ls-files").splitlines())
    paths.update(["notes/a0-note.md", "b-only.txt"])
    objects = args.output / "objects"
    decisions = []
    entries = []
    for name in sorted(paths):
        versions = {}
        for label, root in [("backup", backup), ("A", source), ("B", other)]:
            path = root / name
            versions[label] = digest(path.read_bytes()) if path.is_file() else None
        # Keep A's index/worktree split and deletion, include B's selected note.
        chosen = "B" if name == "b-only.txt" else "A"
        decisions.append({"path": name, **versions, "adopted": chosen})
        candidates = [(name, chosen)]
        if name == "note.txt":
            assert len(set(versions.values())) == 3
            candidates.append(("conflicts/note.device-B.txt", "B"))
        for path, label in candidates:
            sha = versions[label]
            if sha and not (objects / sha).exists():
                root = source if label == "A" else other
                write_new(objects / sha, (root / name).read_bytes())
            entries.append({"path": path, "source": label, "sha256": sha, "version": 1})

    manifest = {"common_commit": baseline, "head": git(source, "rev-parse", "HEAD"),
                "branch": git(source, "branch", "--show-current"), "entries": entries}
    encoded = json.dumps(manifest, sort_keys=True, indent=2).encode()
    write_new(args.output / "manifest.json", encoded)
    write_new(args.output / "differences.json", json.dumps(decisions, indent=2).encode())
    # Restore the Git layers to a new path using R51, then apply the chosen snapshot.
    dest = args.output / "recovered"
    package = args.fixture / "sealed.zip"
    subprocess.run([sys.executable, str(REPO / "handoff.py"), "restore", "--project",
                    "a0-git-import", "--seed", str(seed), "--dest", str(dest),
                    "--package", str(package), "--sha256", digest(package.read_bytes())], check=True)
    saved = json.loads((args.output / "manifest.json").read_bytes())
    for entry in saved["entries"]:
        path = dest / entry["path"]
        sha = entry["sha256"]
        if sha is None:
            assert not path.exists(), path
            continue
        data = (objects / sha).read_bytes()
        assert digest(data) == sha
        if not path.exists():
            write_new(path, data)
        assert digest(path.read_bytes()) == sha, path
    expected = {e["path"] for e in entries if e["sha256"]}
    actual = {p.relative_to(dest).as_posix() for p in dest.rglob("*")
              if ".git" not in p.relative_to(dest).parts and p.is_file()}
    assert actual == expected, actual ^ expected
    for query in [("rev-parse", "HEAD"), ("write-tree",), ("branch", "--show-current")]:
        assert git(dest, *query) == git(source, *query)
    result = {"snapshot_id": "sha256:" + digest(encoded), "entries": len(entries),
              "objects": len(list(objects.iterdir())), "backup_zip_sha256":
              digest((args.fixture / "older-backup.zip").read_bytes()),
              "index_tree": git(dest, "write-tree"), "result": "PASS"}
    write_new(args.output / "result.json", json.dumps(result, indent=2).encode())
    print(json.dumps(result))


if __name__ == "__main__":
    main()
