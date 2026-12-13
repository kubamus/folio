"""Revision-scoped source count and package inventory, independent of benchmark data."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

PACKAGES = ("folio", "folio-core", "folio-platform")
TARGETS = ("x86_64-pc-windows-msvc", "aarch64-apple-darwin")


def output(*args):
    return subprocess.check_output(args, encoding="utf-8").splitlines()


def source_count(path):
    # At the audited revision all inline tests are trailing modules. Other
    # excluded items are single declarations, calls, fields, or braced functions.
    lines = path.read_text(encoding="utf-8").splitlines()
    included = []
    index = 0
    while index < len(lines):
        text = lines[index].strip()
        index += 1
        if text in ("#[cfg(test)]", "#[cfg(all(test, unix))]"):
            if lines[index].strip() == "mod tests;":
                index += 1
                continue
            if not re.match(r"mod \w+ \{", lines[index].strip()):
                raise ValueError(f"Review the test boundary in {path}")
            break
        if text == '#[cfg(feature = "native-benchmark")]':
            declaration = lines[index].strip()
            index += 1
            if declaration.endswith("{"):
                depth = 1
                while depth:
                    depth += lines[index].count("{") - lines[index].count("}")
                    index += 1
            elif not declaration.endswith((",", ";")):
                raise ValueError(f"Review benchmark-only code in {path}")
            continue
        if "/*" in text:
            raise ValueError(f"Review block comments in {path}")
        included.append(text)
    code = [line for line in included if line and not line.startswith("//")]
    return {"physical": len(included), "code": len(code)}


def packages(target,package,edges,direct=False):
    args = ["cargo","tree","--locked","--offline","--target",target,"-p",package,
            "--edges",edges,"--prefix","none","--format","{p}"]
    if direct:
        args += ["--depth","1"]
    nodes = set()
    for line in output(*args):
        match = re.match(r"^(\S+) v([^ ]+)", line)
        if not match:
            raise ValueError(f"Unrecognized cargo tree entry {line}")
        name, version = match.groups()
        if name not in PACKAGES:
            nodes.add((name,version))
    return nodes


def inventory():
    data = {"head":output("git","rev-parse","HEAD")[0],"source":{},"targets":{}}
    for package in PACKAGES:
        paths = output("git","ls-files",f"crates/{package}/src/*.rs")
        source = {path:source_count(Path(path)) for path in paths
                  if Path(path).name not in {"probe.rs","tests.rs"}}
        data["source"][package] = {
            "files":source, **{key:sum(item[key] for item in source.values()) for key in ("code","physical")}
        }
    data["build_script"] = source_count(Path("crates/folio/build.rs"))
    for target in TARGETS:
        direct = {package:packages(target,package,"normal",True) for package in PACKAGES}
        union = set.union(*direct.values())
        normal = packages(target,"folio","normal")
        with_build = packages(target,"folio","normal,build")
        data["targets"][target] = {
            "direct": {p: sorted(nodes) for p,nodes in direct.items()},
            "unique_direct":len(union),"normal":len(normal),
            "normal_names":len({name for name,_ in normal}),
            "transitive_only":len(normal-union),"including_build":len(with_build),
            "packages":sorted(normal),
        }
    lock = tomllib.loads(Path("Cargo.lock").read_text(encoding="utf-8"))
    data["workspace_locked_external"] = sum("source" in item for item in lock["package"])
    return data


if __name__ == "__main__":
    data = inventory()
    with Path(sys.argv[1]).open("x", encoding="utf-8") as file:
        json.dump(data, file, ensure_ascii=False, indent=2)
    for package, record in data["source"].items():
        print(package,record["code"],record["physical"],len(record["files"]))
    print("build script",data["build_script"])
    for target, graph in data["targets"].items():
        print(target,{key:value for key,value in graph.items() if isinstance(value,int)})
    print("workspace locked external",data["workspace_locked_external"])
