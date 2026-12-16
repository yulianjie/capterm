"""Preview or append one CapTerm assistant without modifying existing entries."""
import argparse
import json
import os
from pathlib import Path
import sys
import tempfile
import unicodedata
import uuid


def config_dir():
    if os.name == "nt":
        base = Path(os.environ["APPDATA"])
    elif sys.platform == "darwin":
        base = Path.home() / "Library/Application Support"
    else:
        base = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    return base / "CapTerm"


def load(path):
    if path.is_symlink():
        raise ValueError(f"不支持符号链接 {path}")
    if not path.exists():
        return {}
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError(f"配置格式错误 {path}")
    return data


def line(value, limit=256):
    if not value or len(value.encode()) > limit or any(unicodedata.category(c) == "Cc" for c in value):
        raise ValueError(f"字段不能为空，不能含控制字符或超过 {limit} 字节")
    return value


def profile_id(args, data):
    if args.ssh is not None:
        line(args.ssh, 1024)
        profiles = load(args.data_dir / "settings.json").get("profiles", []) + data.get("quick_hosts", [])
        matches = {p["id"] for p in profiles if p.get("protocol", "ssh") == "ssh"
                   and args.ssh in (p["id"], p["name"])}
        if len(matches) != 1:
            raise ValueError("未找到唯一的 SSH 连接，请核对已保存的连接名或使用连接 ID")
        return line(matches.pop(), 1024)
    if args.wsl is not None:
        name = line(args.wsl)
        if name.strip() != name or name.startswith("-") or name in (".", "..") or any(c in name for c in "/\\:"):
            raise ValueError("WSL 发行版名称无效")
        return f"wsl:{name}"
    return "local:"


def definition(args, data):
    profile = profile_id(args, data)
    directory = line(args.directory.strip(), 4096)
    if profile == "local:":
        folder = Path(directory).expanduser()
        if not folder.is_absolute() or not folder.is_dir():
            raise ValueError("请填写已存在的本机助手目录的绝对路径")
        directory = str(folder)
    elif not directory.startswith("/"):
        raise ValueError("SSH 或 WSL 助手目录请使用目标环境中的绝对路径")
    subdir = args.subdir.strip().replace("\\", "/")
    if subdir and (any(c in subdir for c in ':*?"<>|') or
                   any(not part or part.endswith((".", " ")) for part in line(subdir, 4096).split("/"))):
        raise ValueError("任务子目录必须是项目内相对路径")
    model = args.model.strip()
    if model and (line(model).startswith("-") or any(c.isspace() for c in model) or
                  (args.cli == "dsh" and not all(model.partition("/")))):
        raise ValueError("模型名无效，DSH 请用 provider/model")
    executable = args.executable.strip()
    if executable and line(executable, 4096).startswith("-"):
        raise ValueError("CLI 可执行文件路径无效")
    if args.read_only and args.cli != "codex":
        raise ValueError("文件只读沙箱仅适用于 Codex")
    return {
        "name": line(args.name.strip()), "role": line(args.role.strip()) if args.role else "",
        "description": line(args.description.strip(), 2048), "profile_id": profile,
        "working_dir": directory, "cli": args.cli, "executable": executable,
        "default_model": model, "workspace_read_only": args.read_only,
        "coordination_only": args.coordination_only,
        "workspace_mode": "project_subdirectory" if subdir else "project",
        "project_subdirectory": subdir, "hidden": False, "bypass_permissions": False,
    }


def save(path, data):
    # Stage on the same filesystem. Never truncate the live conversation store.
    staged = tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", newline="\n",
                                         dir=path.parent, delete=False)
    temp = Path(staged.name)
    try:
        with staged as out:
            json.dump(data, out, ensure_ascii=False, allow_nan=False, indent=2)
            out.write("\n")
            out.flush()
            os.fsync(out.fileno())
        os.replace(temp, path)
    finally:
        temp.unlink(missing_ok=True)


def register(args):
    path = args.data_dir / "bots.json"
    data = load(path)
    bots = data.setdefault("bots", [])
    if not isinstance(bots, list):
        raise ValueError("bots.json 中的 bots 必须是数组")
    bot = definition(args, data)
    if args.project is not None:
        project = line(args.project.strip())
        if project == "default":
            bot["visible_project_id"] = project
        else:
            projects = data.get("projects", [])
            matches = [p["id"] for p in projects if p["id"] == project]
            if not matches:
                matches = [p["id"] for p in projects if p["name"] == project]
            if len(matches) != 1:
                raise ValueError("未找到唯一的项目，请核对项目名或使用项目 ID")
            bot["visible_project_id"] = matches[0]
    for current in bots:
        if current["name"].lower() != bot["name"].lower():
            continue
        differences = [k for k, v in bot.items() if current.get(k, False if isinstance(v, bool) else "") != v]
        if args.project is None and current.get("visible_project_id") is not None:
            differences.append("visible_project_id")
        if differences:
            raise ValueError("同名助手已存在，请在工作台核对或编辑。不同字段 " + ", ".join(differences))
        return {"status": "existing", "id": current["id"], "name": current["name"]}
    if not args.apply:
        return {"status": "preview", "file": str(path), "bot": bot}
    bot["id"] = str(uuid.uuid4())
    bots.append(bot)
    save(path, data)
    if bot not in load(path)["bots"]:
        raise ValueError("注册后的回读校验失败，请在工作台核对")
    return {"status": "created", "id": bot["id"], "name": bot["name"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--name", required=True)
    parser.add_argument("--directory", required=True)
    parser.add_argument("--description", required=True)
    parser.add_argument("--role", default="")
    parser.add_argument("--project", help="Limit visibility to a project by ID or unique name (default for the default project)")
    parser.add_argument("--cli", choices=["codex", "claude", "pi", "opencode", "dsh"], default="codex")
    parser.add_argument("--model", default="")
    parser.add_argument("--executable", default="")
    workspace = parser.add_mutually_exclusive_group()
    workspace.add_argument("--subdir", default="")
    workspace.add_argument("--coordination-only", action="store_true",
                           help="Coordinate via text in the assistant directory without a project mapping")
    parser.add_argument("--read-only", action="store_true")
    target = parser.add_mutually_exclusive_group()
    target.add_argument("--ssh", metavar="PROFILE")
    target.add_argument("--wsl", metavar="DISTRO")
    parser.add_argument("--data-dir", type=Path, default=config_dir())
    parser.add_argument("--apply", action="store_true", help="Write the registration instead of previewing it")
    args = parser.parse_args()
    if not args.apply:
        return register(args)
    if not args.data_dir.is_absolute() or not args.data_dir.is_dir():
        raise ValueError("请先确认 CapTerm 配置目录的绝对路径")
    # CapTerm's store_write_lock locks the whole file. Keep the lock through read-back.
    with (args.data_dir / "bots-write.lock").open("a+b") as lock:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return register(args)


if __name__ == "__main__":
    try:
        print(json.dumps(main(), ensure_ascii=False))
    except (OSError, ValueError, KeyError, TypeError) as exc:
        sys.exit(f"注册未确认，请检查配置和工作台写入状态。{exc}")
