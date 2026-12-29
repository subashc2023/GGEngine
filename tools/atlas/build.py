"""Build GGEngine's offline atlas from committed Git objects with Python 3.11+."""

import argparse
import json
import shutil
import subprocess
import sys
import tomllib
from collections import defaultdict
from pathlib import Path

from repograph_data import snapshot

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
SOURCE = (".rs", ".slang", ".luau")


def git(*args, stdin=None):
    return subprocess.run(
        ["git", *args], cwd=ROOT, input=stdin, stdout=subprocess.PIPE, check=True
    ).stdout


def blobs(objects):
    """Read many files in one Git process. Blob contents can contain any delimiter."""
    stream = git(
        "cat-file", "--batch", stdin="".join(f"{o}\n" for o in objects).encode()
    )
    pos = 0
    for obj in objects:
        end = stream.index(b"\n", pos)
        header = stream[pos:end].split()
        if header[1] != b"blob":
            raise ValueError(f"Expected a file at {obj}")
        size = int(header[2])
        yield obj, stream[end + 1 : end + 1 + size].decode()
        pos = end + size + 2


def history(head):
    # With renames off, a move transfers every line between its old and new paths.
    # Comparing a merge with its first parent accounts for side branches exactly once.
    log = git(
        "log",
        "--first-parent",
        "--reverse",
        "--diff-merges=first-parent",
        "--format=@%H%x09%cs%x09%s",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--raw",
        "--no-abbrev",
        "--numstat",
        "-z",
        head,
    )
    records = iter(log.split(b"\0"))
    commits, paths, counts, manifests = [], {}, {}, {}
    for raw in records:
        if not raw:
            continue
        if raw.startswith(b"@"):
            rev, date, subject = raw[1:].decode().split("\t", 2)
            commit = {
                "sha": rev,
                "date": date,
                "title": subject,
                "changes": [],
                "manifests": {},
            }
            commits.append(commit)
            deleted = set()
        elif raw.lstrip(b"\n").startswith(b":"):
            *_, oid, status = raw.split()
            path = next(records).decode()
            if status == b"D":
                deleted.add(path)
            if path.endswith("/Cargo.toml") and "/vendor/" not in path:
                obj = None if status == b"D" else oid.decode()
                commit["manifests"][path.removesuffix("/Cargo.toml")] = obj
                if obj:
                    manifests[obj] = None
        else:
            added, removed, path = raw.decode().split("\t", 2)
            index = paths.setdefault(path, len(paths))
            if path in deleted:
                counts.pop(index)
                lines = None
            else:
                lines = 0
                if path.endswith(SOURCE) and "/vendor/" not in path:
                    lines = counts.get(index, 0) + int(added) - int(removed)
                    if lines < 0:
                        raise ValueError(f"Negative size at {rev} in {path}")
                counts[index] = lines
            commit["changes"].append([index, lines])
    return commits, list(paths), {oid: tomllib.loads(s) for oid, s in blobs(manifests)}


def graph(active):
    """Collect internal edges by package name, preserving simultaneous dependency kinds."""
    names = {doc["package"]["name"]: path for path, doc in active.items()}
    packages = {}
    for path, doc in active.items():
        edges = defaultdict(set)
        for table in [doc, *doc.get("target", {}).values()]:
            for section, kind in [
                ("dependencies", "normal"),
                ("build-dependencies", "build"),
                ("dev-dependencies", "test"),
            ]:
                for alias, spec in table.get(section, {}).items():
                    spec = spec if isinstance(spec, dict) else {}
                    dep = spec.get("package", alias)
                    if dep in names and names[dep] != path:
                        edges[dep].add("optional" if spec.get("optional") else kind)
        packages[doc["package"]["name"]] = {
            "path": path,
            "deps": {dep: sorted(kinds) for dep, kinds in edges.items()},
        }
    return packages


def code_files(head):
    names = git("ls-tree", "-r", "--name-only", "-z", head).decode().split("\0")
    sources = {
        f"{head}:{name}": name
        for name in names
        if name.endswith(
            (
                *SOURCE,
                ".lua",
                ".py",
                ".js",
                ".ts",
                "Cargo.toml",
                ".luaurc",
                "tsconfig.json",
                "jsconfig.json",
            )
        )
        and "/vendor/" not in name
    }
    return {sources[obj]: src for obj, src in blobs(sources)}


def module_docs(sources):
    """Index the first paragraph of each Rust module's own documentation."""
    docs = {}
    for name, src in sources.items():
        if not name.endswith(".rs"):
            continue
        lines = []
        for line in src.splitlines():
            if line.startswith("//! "):
                lines.append(line[4:].strip())
            elif lines or not line.startswith(("//", "#!")) and line.strip():
                break
        if lines:
            docs[name] = " ".join(lines)
    return docs


def extract(ref, with_code):
    if git("rev-parse", "--is-shallow-repository").strip() == b"true":
        raise ValueError("The atlas needs the complete first-parent history.")
    head = (
        git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}")
        .decode()
        .strip()
    )
    commits, paths, docs = history(head)
    graphs, active = [], {}
    for commit in commits:
        changes = commit.pop("manifests")
        if changes:
            for path, oid in changes.items():
                if oid:
                    active[path] = docs[oid]
                else:
                    del active[path]
            packages = graph(active)
            if not graphs or graphs[-1] != packages:
                graphs.append(packages)
        commit["graph"] = len(graphs) - 1
    sources = code_files(head)
    code = None
    if with_code:
        try:
            code = snapshot(sources, {path: i for i, path in enumerate(paths)})
        except (
            OSError,
            ValueError,
            IndexError,
            KeyError,
            subprocess.CalledProcessError,
        ) as error:
            raise SystemExit(
                f"Cannot export the Repograph index ({error}). Use --no-code for the file map alone."
            ) from error
    return {
        "version": 2,
        "code": code,
        "branch": git("rev-parse", "--abbrev-ref", "HEAD").decode().strip(),
        "reachable": int(git("rev-list", "--count", head)),
        "paths": paths,
        "graphs": graphs,
        "commits": commits,
        "modules": module_docs(sources),
    }


def encode(data):
    return json.dumps(data, ensure_ascii=False, separators=(",", ":")).replace(
        "<", "\\u003c"
    )


def render(data):
    files = ["atlas.css", "icons.js", "graph.js", "zoom.js", "atlas.js", "guide.json"]
    html = (HERE / "index.html").read_text(encoding="utf-8")
    for file in files:
        html = html.replace(
            "{{" + file + "}}", (HERE / file).read_text(encoding="utf-8")
        )
    return html.replace("{{data}}", encode(data))


def svg(data):
    """Run the same layout as the browser, with the repository data on stdin."""
    script = "const data = JSON.parse(require('node:fs').readFileSync(0,'utf8'));\n"
    for file in ["icons.js", "graph.js"]:
        script += (HERE / file).read_text(encoding="utf-8") + "\n"
    script += "process.stdout.write(overview());"
    return subprocess.run(
        ["node", "-e", script],
        input=encode(data).encode(),
        stdout=subprocess.PIPE,
        check=True,
    ).stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "-o", "--output", type=Path, default=ROOT / "target/atlas/index.html"
    )
    parser.add_argument("--json", type=Path, help="Also export the Git and Cargo data.")
    parser.add_argument(
        "--svg", type=Path, help="Also save the current map as SVG (requires Node.js)."
    )
    parser.add_argument(
        "--at",
        default="HEAD",
        help="End history at this Git revision and index its code.",
    )
    parser.add_argument(
        "--no-code", action="store_true", help="Skip Repograph and embedded source."
    )
    args = parser.parse_args()
    if args.svg and not shutil.which("node"):
        parser.error("--svg requires Node.js. The browser can also export the map.")
    with_code = not args.no_code and bool(shutil.which("repograph"))
    if not args.no_code and not with_code:
        print(
            "Repograph is unavailable. Building without function links or source.",
            file=sys.stderr,
        )
    data = extract(args.at, with_code)
    if code := data["code"]:
        print(
            f"Repograph: {len(code['functions']):,} functions, {len(code['edges']):,} resolved call sites"
        )
        for gap in code["gaps"]:
            print(f"Partial analysis: {gap}", file=sys.stderr)
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(encode(data), encoding="utf-8")
    if args.svg:
        args.svg.parent.mkdir(parents=True, exist_ok=True)
        args.svg.write_bytes(svg(data))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(render(data), encoding="utf-8")
    print(
        f"{len(data['commits']):,} commits, {len(data['graphs'][-1])} packages → {args.output}"
    )


if __name__ == "__main__":
    main()
