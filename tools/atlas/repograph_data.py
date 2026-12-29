"""Export direct calls from a fresh Repograph index of the selected Git tree."""

import base64
import re
import subprocess
import tempfile
import zlib
from pathlib import Path


class Index:
    """Read the Postcard prefix of Repograph 0.1's index (src/index.rs, through loose).

    The CLI answers one symbol at a time. The index identifies both endpoints
    even when two definitions have the same name and line. Check the CLI's counts
    before accepting this private format.
    """

    def __init__(self, path):
        self.buf = path.read_bytes()
        self.pos = 0

    def number(self):
        n = 0
        for shift in range(0, 70, 7):
            b = self.buf[self.pos]
            self.pos += 1
            n |= (b & 127) << shift
            if b < 128:
                return n
        raise ValueError("Invalid Postcard integer")

    def string(self):
        size = self.number()
        start = self.pos
        self.pos += size
        return self.buf[start : self.pos].decode()

    def rows(self, expected=None):
        n = self.number()
        if n > len(self.buf) - self.pos or (expected is not None and n != expected):
            raise ValueError(
                f"Unexpected Repograph table size {n}, expected {expected}"
            )
        return range(n)

    def read(self, counts, paths):
        n = self.number
        n()  # maker
        for _ in range(2):  # seen, outside
            for _ in self.rows():
                self.string()
                for _ in range(3):
                    n()
        gaps = []
        for _ in self.rows():
            n()  # language
            gaps.append(self.string())
        for _ in self.rows():  # packed
            n()
        files = [paths[self.string()] for _ in self.rows(counts[0])]
        owners = [self.string() for _ in self.rows()]
        ids, functions = {}, []
        for i in self.rows(counts[1]):
            name, owner, file = self.string(), owners[n()], files[n()]
            line, _top, end, kind = n(), n(), n(), n()
            if kind > 10 or end < line:
                raise ValueError("Invalid Repograph definition")
            if kind in (0, 1):  # What::Fn, What::Test
                ids[i] = len(functions)
                functions.append([file, line, end, name, owner, kind, 0])
        for _ in range(2):  # starts, shared_lines
            for _ in self.rows():
                n()
                n()
        edges = []
        for _ in self.rows(counts[2]):
            target, caller, line, guess = n(), n(), n(), n()
            if max(target, caller) >= counts[1] or guess > 1:
                raise ValueError("Invalid Repograph link")
            if caller in ids:
                if guess:
                    functions[ids[caller]][6] += 1
                elif target in ids:
                    source = functions[ids[caller]]
                    if not source[1] <= line <= source[2]:
                        raise ValueError("Call site outside its definition")
                    edges.append([ids[caller], ids[target], line])
        for _ in self.rows():  # loose_names
            self.string()
        for _ in self.rows():
            _name, caller, _line = n(), n(), n()
            if caller in ids:
                functions[ids[caller]][6] += 1
        return {"functions": functions, "edges": edges, "gaps": gaps}


def snapshot(sources, paths):
    """Keep edits, untracked files and the checkout's live index out of this build."""
    with tempfile.TemporaryDirectory(prefix="gg-atlas-") as folder:
        root = Path(folder)
        for name, src in sources.items():
            path = root / name
            if not path.resolve().is_relative_to(root.resolve()):
                raise ValueError(f"Bad source path {name}")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(src.encode())
        result = subprocess.run(
            ["repograph", "-C", folder, "index"],
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        )
        counts = re.search(
            r"(\d+) files, (\d+) definitions, (\d+) links", result.stdout
        )
        if not counts:
            raise ValueError(f"Unexpected index report: {result.stdout}")
        code = Index(root / ".repograph/index").read(
            tuple(map(int, counts.groups())), paths
        )
        # Inflate only the file being read. The page can open from disk without a server.
        code["sources"] = {
            paths[name]: base64.b64encode(zlib.compress(src.encode())).decode()
            for name, src in sources.items()
            if name.endswith((".rs", ".slang", ".luau", ".lua", ".py", ".js", ".ts"))
        }
        return code
