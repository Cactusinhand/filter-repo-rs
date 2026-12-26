#!/usr/bin/env python3
"""Time one directory rename in a disposable bare clone and verify every snapshot."""

import argparse
import ctypes
import hashlib
import json
import math
import os
import platform
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


class InvalidHistory(ValueError):
    """The fixture, map, or output violates the benchmark contract."""


# Ignore ambient repository selection, optional config, credentials and debug flags.
ENV = {
    k: v
    for k, v in os.environ.items()
    if not k.startswith(("GIT_", "FILTER_REPO", "FRRS_", "SSH_"))
}
ENV.update(
    GIT_CONFIG_GLOBAL=os.devnull,
    GIT_CONFIG_NOSYSTEM="1",
    GIT_TERMINAL_PROMPT="0",
    GIT_ALLOW_PROTOCOL="file",
    GIT_NO_REPLACE_OBJECTS="1",
    GIT_CONFIG_COUNT="3",
    GIT_CONFIG_KEY_0="maintenance.auto",
    GIT_CONFIG_VALUE_0="false",
    GIT_CONFIG_KEY_1="gc.auto",
    GIT_CONFIG_VALUE_1="0",
    GIT_CONFIG_KEY_2="core.hooksPath",
    GIT_CONFIG_VALUE_2=os.devnull,
    GIT_AUTHOR_NAME="Audit",
    GIT_COMMITTER_NAME="Audit",
    GIT_AUTHOR_EMAIL="audit@example.invalid",
    GIT_COMMITTER_EMAIL="audit@example.invalid",
    GIT_AUTHOR_DATE="2021-02-01T10:00:00Z",
    GIT_COMMITTER_DATE="2021-02-01T10:00:00Z",
    GIT_DEFAULT_HASH="sha1",
    LC_ALL="C",
    NO_COLOR="1",
)


def git(repo, *args, data=b"", raw=False):
    output = subprocess.run(
        ["git", *args],
        cwd=repo,
        env=ENV,
        input=data,
        capture_output=True,
        check=True,
    ).stdout
    return output if raw else output.rstrip(b"\n")


def changed_fields(before, after):
    """Identify message edits separately from propagated parent or target IDs."""

    def split(payload):
        header, sep, body = payload.partition(b"\n\n")
        if not sep:
            raise InvalidHistory("missing object header separator")
        fields = {"message": body}
        for line in header.split(b"\n"):
            key = line.partition(b" ")[0]
            name = (
                key.decode()
                if key in (b"tree", b"parent", b"object", b"tag")
                else "other_headers"
            )
            fields.setdefault(name, []).append(line)
        return fields

    left, right = split(before), split(after)
    return {
        key for key in left.keys() | right.keys() if left.get(key) != right.get(key)
    }


@contextmanager
def pipe(repo, *args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE):
    """Keep both big Git object streams and Git diagnostics out of the JSON report."""
    with subprocess.Popen(
        ["git", *args],
        cwd=repo,
        env=ENV,
        stdin=stdin,
        stdout=stdout,
        stderr=subprocess.DEVNULL,
    ) as process:
        try:
            yield process
        except BaseException:
            process.kill()
            raise
    if process.returncode:
        raise InvalidHistory(f"git {args[0]} failed with status {process.returncode}")


def smoke(repo, directory, *, link_roots=False):
    """Two unrelated histories meet under one annotated tag, independent of main."""
    git(repo.parent, "init", "-q", "--bare", "-b", "main", repo)

    def commit(subject, names, *parents):
        files = b"".join(
            b"100644 blob "
            + git(repo, "hash-object", "-w", "--stdin", data=name)
            + b"\t"
            + name
            + b"\n"
            for name in names
        )
        tree = git(repo, "mktree", data=files)
        root = git(
            repo,
            "mktree",
            data=b"040000 tree " + tree + b"\t" + directory.encode() + b"\n",
        )
        return git(
            repo,
            "commit-tree",
            root,
            *(a for p in parents for a in ("-p", p)),
            data=subject,
        )

    main = commit(b"main\n", [b"main.txt"])
    left = commit(b"left\n", [b"left.txt"])
    right = commit(b"right\n", [b"right.txt"], *([left] if link_roots else []))
    both = commit(b"merge\n", [b"left.txt", b"right.txt"], left, right)
    git(repo, "update-ref", "refs/heads/main", main)
    git(repo, "tag", "light", main)
    git(repo, "tag", "-m", "release", "release", both)
    blob = git(repo, "rev-parse", f"main:{directory}/main.txt")
    git(repo, "tag", "-m", "payload", "payload", blob)
    git(repo, "tag", "payload-direct", blob)


# Match the original dc53136 benchmark, including tag placement and timestamps.
DAGS = {
    "dag10": (10_000, 101, 300),
    "dag100": (100_000, 1_001, 3_000),
    "dag300": (300_000, 2_001, 6_000),
    "dag1m": (1_000_000, 2_001, 6_000),
}


def generate(repo, commits, heads, tags):
    """Use odd marks for blobs and even marks for commits. Every tenth commit merges."""
    git(repo.parent, "init", "-q", "--bare", "-b", "main", repo)
    line = b"abcdeFGHIJ0123456789  lots of ordinary text. " * 15
    with pipe(
        repo,
        "fast-import",
        "--quiet",
        "--done",
        stdin=subprocess.PIPE,
        stdout=subprocess.DEVNULL,
    ) as proc:
        write = proc.stdin.write

        def change(i):
            write(f"M 100644 :{2 * i - 1} src/p{i % 128:04}.txt\n".encode())

        for i in range(1, commits + 1):
            prefix = f"iteration {i:09} ".encode() + (
                b"audit_marker_80 " if i % 11 == 0 else b"observed_value_ "
            )
            write(f"blob\nmark :{2 * i - 1}\ndata 512\n".encode())
            write(prefix + line[: 511 - len(prefix)] + b"\n\n")
            branch = "_side" if i % 10 == 8 else "main"
            msg = f"chore {i:08}\n"
            write(
                f"commit refs/heads/{branch}\nmark :{2 * i}\ncommitter Audit <audit@example.invalid> {1600000000 + i} +0000\ndata {len(msg)}\n{msg}".encode()
            )
            if i > 1:
                parent = i - 2 if i % 10 == 9 else i - 1
                write(f"from :{2 * parent}\n".encode())
            if i % 10 == 0:
                write(f"merge :{2 * (i - 2)}\n".encode())
                change(i - 2)
            change(i)
            write(b"\n")
        write(b"reset refs/heads/_side\n\n")
        for i in range(heads - 1):
            tip = ((i + 1) * commits // heads // 10) * 10 - 2
            write(f"reset refs/heads/team/line-{i:05}\nfrom :{2 * tip}\n\n".encode())
        for i in range(tags):
            tip = 1 + i * 7919 % commits
            if i % 2:
                msg = f"annotated snapshot {i}\n"
                write(
                    f"tag rel-{i:05}\nfrom :{2 * tip}\ntagger Audit <audit@example.invalid> {1600000000 + commits + i} +0000\ndata {len(msg)}\n{msg}\n".encode()
                )
            else:
                write(f"reset refs/tags/light-{i:05}\nfrom :{2 * tip}\n\n".encode())
        write(b"done\n")
        proc.stdin.close()
    git(repo, "pack-refs", "--all")


def expected_tree(raw, rename, width):
    """Apply a top-level rename to raw tree entries. Reused subtree IDs cover all descendants."""
    old, new = rename
    entries = {}
    off = 0
    matched = False
    while off < len(raw):
        end = raw.index(b"\0", off)
        mode, name = raw[off:end].split(b" ", 1)
        oid = raw[end + 1 : end + 1 + width]
        off = end + 1 + width
        if mode == b"40000" and name == old:
            name = new
            matched = True
        if name in entries or len(oid) != width:
            raise InvalidHistory("ambiguous or malformed source tree")
        # Git's own export normalizes the group-writable bit on early git/git files.
        if mode == b"100664":
            mode = b"100644"
        entries[name] = mode + b" " + name + b"\0" + oid
    # Git sorts tree names as if they ended in a slash.
    order = sorted(
        entries, key=lambda k: k + (b"/" if entries[k].startswith(b"40000 ") else b"")
    )
    data = b"".join(entries[name] for name in order)
    digest = hashlib.sha1 if width == 20 else hashlib.sha256
    return digest(b"tree " + str(len(data)).encode() + b"\0" + data).digest(), matched


def history(repo):
    with pipe(repo, "log", "--all", "--no-show-signature", "--format=%H %T %P") as proc:
        for row in proc.stdout:
            oid, tree, *parents = row.split()
            yield oid, tree, b"".join(parents)


def refs(repo):
    data = git(
        repo,
        "for-each-ref",
        "--format=%(refname) %(objecttype) %(objectname) %(*objecttype) %(*objectname) %(tag)",
    )
    out = {}
    for row in data.splitlines():
        name, kind, oid, target_type, target, embedded = row.split(b" ", 5)
        out[name] = (kind, target_type or kind, target or oid, embedded)
    return out


def read_map(repo, n):
    mapping = {}
    with (repo / "filter-repo" / "commit-map").open("rb") as file:
        for line in file:
            old, new = line.split()
            if len(old) != n or len(new) != n or old in mapping or new == b"0" * n:
                raise InvalidHistory("missing, duplicate, or invalid commit-map entry")
            mapping[old] = new
    if not mapping or len(set(mapping.values())) != len(mapping):
        raise InvalidHistory("expected one distinct target per commit")
    return mapping


def verify(source, repo, rename):
    width = len(git(source, "rev-parse", "HEAD")) // 2
    if width not in (20, 32):
        raise InvalidHistory("unsupported Git object format")
    m = read_map(repo, 2 * width)
    before = refs(source)
    after = refs(repo)
    stats = {
        "commits": len(m),
        "roots": 0,
        "merges": 0,
        "octopus": 0,
        "renamed": 0,
        "heads": sum(k.startswith(b"refs/heads/") for k in before),
        "tags": sum(k.startswith(b"refs/tags/") for k in before),
        "parent_errors": 0,
        "tree_errors": 0,
        "ref_errors": len(before.keys() ^ after.keys()),
    }
    stats["blob_tags"] = sum(
        name.startswith(b"refs/tags/") and kind == b"blob"
        for name, (_, kind, _, _) in before.items()
    )
    for name in before.keys() & after.keys():
        kind, target_type, oid, embedded = before[name]
        # Direct blob tags have no commit-map entry. Their content must be identical.
        stats["ref_errors"] += (kind, target_type, m.get(oid, oid), embedded) != after[
            name
        ]
    stats["ref_errors"] += git(source, "symbolic-ref", "HEAD") != git(
        repo, "symbolic-ref", "HEAD"
    )
    actual = {oid: (tree, parents) for oid, tree, parents in history(repo)}
    stats["output_roots"] = sum(not parents for _, parents in actual.values())
    if len(actual) != len(m):
        raise InvalidHistory("output commit count differs from commit-map")
    names = tuple(name.encode() for name in rename)
    # Spool just the request IDs to avoid a pipe deadlock and keep raw trees out of RAM.
    with tempfile.TemporaryFile() as requests, tempfile.TemporaryFile() as ids:
        for oid, tree, parents in history(source):
            if oid not in m or m[oid] not in actual:
                raise InvalidHistory("source commit missing from map or destination")
            stats["roots"] += not parents
            stats["merges"] += len(parents) > width * 2
            stats["octopus"] += len(parents) > width * 4
            expected = b"".join(
                m[parents[i : i + 2 * width]] for i in range(0, len(parents), 2 * width)
            )
            stats["parent_errors"] += actual[m[oid]][1] != expected
            requests.write(tree + b"\n")
            ids.write(oid + tree)
        requests.seek(0)
        ids.seek(0)
        with pipe(source, "cat-file", "--batch", stdin=requests) as proc:
            for header in proc.stdout:
                oid = ids.read(2 * width)
                tree, kind, size = header.split()
                if kind != b"tree" or not oid or ids.read(2 * width) != tree:
                    raise InvalidHistory("invalid tree batch")
                raw = proc.stdout.read(int(size))
                if proc.stdout.read(1) != b"\n":
                    raise InvalidHistory("truncated tree")
                want, changed = expected_tree(raw, names, width)
                stats["renamed"] += changed
                stats["tree_errors"] += want.hex().encode() != actual.pop(m.pop(oid))[0]
        if actual or m or ids.read(1):
            raise InvalidHistory("incomplete source mapping or tree batch")
    git(repo, "fsck", "--full", "--no-dangling")
    stats["fsck"] = True
    return stats


@contextmanager
def workspace():
    # Only remove this invocation's private temp directory. Preview all paths
    # without following symlinks and never accept a caller-supplied cleanup root.
    root = Path(tempfile.mkdtemp(prefix="frr-history-")).resolve()
    try:
        yield root
    finally:
        inventory = [p.relative_to(root) for p in root.rglob("*")]
        if root.parent != Path(tempfile.gettempdir()).resolve() or any(
            ".." in item.parts for item in inventory
        ):
            raise RuntimeError("unexpected temporary workspace layout")
        shutil.rmtree(root)


if sys.platform == "darwin":
    LIBPROC = ctypes.CDLL("/usr/lib/libproc.dylib")

    def resident(pid):
        info = (ctypes.c_uint64 * 12)()
        if LIBPROC.proc_pidinfo(pid, 4, 0, info, ctypes.sizeof(info)) != ctypes.sizeof(
            info
        ):
            return 0, []
        children = (ctypes.c_int * 128)()
        count = LIBPROC.proc_listchildpids(pid, children, ctypes.sizeof(children))
        return info[1], children[: max(count, 0)]
else:

    def resident(pid):
        task = Path("/proc") / str(pid)
        try:
            pages = int((task / "statm").read_text().split()[1])
            children = (task / "task" / str(pid) / "children").read_text()
            return pages * os.sysconf("SC_PAGE_SIZE"), list(map(int, children.split()))
        except (OSError, IndexError, ValueError):
            # A short-lived child may exit while this sample is being read.
            return 0, []


def measure(cmd, repo):
    start = time.perf_counter()
    main = total = 0
    with subprocess.Popen(
        cmd,
        cwd=repo,
        env=ENV,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    ) as proc:
        try:
            while proc.poll() is None:
                sample, pending = resident(proc.pid)
                main = max(main, sample)
                seen = {proc.pid}
                while pending:
                    pid = pending.pop()
                    if pid < 2 or pid in seen:
                        continue
                    seen.add(pid)
                    rss, children = resident(pid)
                    sample += rss
                    pending.extend(children)
                total = max(total, sample)
                if time.perf_counter() - start > 1800:
                    raise InvalidHistory("CLI exceeded 30 minutes")
                time.sleep(0.012)
        except BaseException:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL)
            raise
    return {
        "exit": proc.returncode,
        "seconds": round(time.perf_counter() - start, 4),
        "peak_main_mib": round(main / 2**20, 2) if main else None,
        "peak_tree_mib": round(total / 2**20, 2) if total else None,
    }


def validate_seed(repo):
    if not repo.is_dir() or git(repo, "rev-parse", "--is-bare-repository") != b"true":
        raise InvalidHistory("expected a trusted local bare repository")
    if (
        Path(os.fsdecode(git(repo, "rev-parse", "--absolute-git-dir"))).resolve()
        != repo
    ):
        raise InvalidHistory("expected the root of the bare repository")
    if (
        (repo / "objects/info/alternates").exists()
        or any((repo / "objects/pack").glob("*.promisor"))
        or git(repo, "rev-parse", "--is-shallow-repository") != b"false"
    ):
        raise InvalidHistory("expected a complete, independent seed")
    if any(not name.startswith((b"refs/heads/", b"refs/tags/")) for name in refs(repo)):
        raise InvalidHistory("expected a seed containing only branches and tags")
    git(repo, "symbolic-ref", "HEAD")


def ref_digest(repo):
    # Include the annotated tag objects, not just their peeled targets.
    digest = hashlib.sha256(git(repo, "symbolic-ref", "HEAD", raw=True))
    digest.update(git(repo, "show-ref", "--head", raw=True))
    return digest.digest()


def output_digest(repo):
    digest = hashlib.sha256(ref_digest(repo))
    for name in ("commit-map", "ref-map"):
        path = repo / "filter-repo" / name
        if name == "ref-map" and not path.exists():
            continue
        digest.update(name.encode())
        with path.open("rb") as stream:
            while chunk := stream.read(1024 * 1024):
                digest.update(chunk)
    return digest.hexdigest()


def comparison(baseline, candidate, fingerprint):
    result = {"output_sha256": fingerprint}
    for field in ("seconds", "peak_main_mib", "peak_tree_mib"):
        before = [r[field] for r in baseline["runs"]]
        after = [r[field] for r in candidate["runs"]]
        change = None
        if all(before) and all(after):
            change = round(
                100 * (statistics.median(after) / statistics.median(before) - 1), 3
            )
        result[field + "_change_percent"] = change
    return result


def run_trial(seed, initial, names, cmd, runs, expected, compare):
    with workspace() as trial:
        replica = trial / "clone"
        git(trial, "clone", "--bare", "--no-hardlinks", "--quiet", seed, replica)
        if (
            ref_digest(replica) != initial
            or (replica / "objects/info/alternates").exists()
        ):
            raise InvalidHistory("clone does not match seed")
        result = measure(cmd, replica)
        runs.append(result)
        if result["exit"]:
            raise InvalidHistory("CLI stopped before verification")
        result.update(verify(seed, replica, names))
        if ref_digest(seed) != initial:
            raise InvalidHistory("seed changed during benchmark")
        if result["parent_errors"] or result["tree_errors"] or result["ref_errors"]:
            raise InvalidHistory("rewrite integrity check failed")
        if not result["renamed"]:
            raise InvalidHistory("the selected directory never occurred")
        if expected:
            total, heads, tags = expected
            if (
                result["commits"],
                result["merges"],
                result["heads"],
                result["tags"],
            ) != (total, total // 10, heads, tags):
                raise InvalidHistory("unexpected synthetic history")
        if compare:
            return output_digest(replica)


def run(opts, report):
    programs = [(opts.binary.resolve(strict=True), report)]
    if opts.baseline:
        report["baseline"] = {"runs": []}
        programs.insert(0, (opts.baseline.resolve(strict=True), report["baseline"]))
    for binary, group in programs:
        group["binary_sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
    with workspace() as root:
        seed = root / "seed"
        if opts.seed:
            seed = opts.seed.resolve(strict=True)
        elif opts.case == "smoke":
            smoke(seed, "src")
        else:
            generate(seed, *DAGS[opts.case])
        validate_seed(seed)
        report["git"] = git(seed, "--version").decode()
        report["head"] = git(seed, "rev-parse", "HEAD").decode()
        names = opts.rename or (
            ("Documentation", "docs-audit") if opts.seed else ("src", "dst")
        )
        flags = ["--quiet", "--path-rename", f"{names[0]}/:{names[1]}/"]
        report["flags"] = flags
        initial = ref_digest(seed)
        expected = None if opts.seed else DAGS.get(opts.case)
        fingerprint = None
        for iteration in range(opts.repeat):
            order = reversed(programs) if iteration % 2 else programs
            for binary, group in order:
                current = run_trial(
                    seed,
                    initial,
                    names,
                    [binary, *flags],
                    group["runs"],
                    expected,
                    bool(opts.baseline),
                )
                if fingerprint is not None and current != fingerprint:
                    raise InvalidHistory("rewrite outputs differ across trials")
                fingerprint = current
        for _, group in programs:
            group["median_seconds"] = statistics.median(
                r["seconds"] for r in group["runs"]
            )
        if opts.baseline:
            report["comparison"] = comparison(report["baseline"], report, fingerprint)
        if opts.max_seconds and report["median_seconds"] > opts.max_seconds:
            raise InvalidHistory("median CLI time exceeded the configured limit")
        if opts.max_rss_mib and any(
            r["peak_tree_mib"] is None or r["peak_tree_mib"] > opts.max_rss_mib
            for r in report["runs"]
        ):
            raise InvalidHistory("peak RSS unavailable or over the configured limit")


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "binary", type=Path, help="path to a trusted filter-repo-rs binary"
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        help="compare with another trusted binary on the same seed",
    )
    inputs = parser.add_mutually_exclusive_group()
    inputs.add_argument("--case", choices=["smoke", *DAGS], default="smoke")
    inputs.add_argument(
        "--seed", type=Path, help="a trusted local bare clone, with no other refs"
    )
    parser.add_argument(
        "--rename",
        help="top-level directories, for example Documentation/:docs-audit/ (only with --seed)",
    )
    parser.add_argument("--repeat", type=int, choices=range(1, 11), default=1)
    parser.add_argument("--max-seconds", type=float)
    parser.add_argument("--max-rss-mib", type=float)
    opts = parser.parse_args()
    if opts.rename is not None:
        names = [name.removesuffix("/") for name in opts.rename.split(":")]
        if (
            not opts.seed
            or len(set(names)) != 2
            or len(names) != 2
            or any(
                not name or "/" in name or "\\" in name or name in {".", ".."}
                for name in names
            )
        ):
            parser.error(
                "--rename requires --seed and distinct top-level directory names"
            )
        opts.rename = tuple(names)
    for limit in (opts.max_seconds, opts.max_rss_mib):
        if limit is not None and (not math.isfinite(limit) or limit <= 0):
            parser.error("limits must be finite and positive")
    return opts


def main():
    opts = arguments()
    report = {
        "case": "local" if opts.seed else opts.case,
        "platform": platform.system(),
        "architecture": platform.machine(),
        "runs": [],
        "passed": False,
    }
    try:
        run(opts, report)
        report["passed"] = True
    except InvalidHistory as err:
        report["failure"] = str(err)
    except (OSError, subprocess.CalledProcessError, KeyError, ValueError) as err:
        # Git errors, filenames and parse failures may contain private input.
        report["failure"] = f"fixture or validation failed ({type(err).__name__})"
    print(json.dumps(report, indent=2))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
