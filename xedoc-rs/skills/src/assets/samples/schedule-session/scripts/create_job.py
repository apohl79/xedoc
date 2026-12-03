#!/usr/bin/env python3
"""Install a recurring Xedoc session task with the native user scheduler."""

import argparse
import datetime as dt
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import uuid
import xml.etree.ElementTree as ET


PRESETS = {
    "daily-0": [(0, 0, None)],
    "daily-9": [(9, 0, None)],
    "twice-daily": [(0, 0, None), (12, 0, None)],
    "every-6h": [(0, 0, None), (6, 0, None), (12, 0, None), (18, 0, None)],
    "every-2h": [(hour, 0, None) for hour in range(0, 24, 2)],
    "hourly": [(hour, 0, None) for hour in range(24)],
}
WEEKDAYS = (
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
)
LABEL_PREFIX = "io.xedoc.session-job."
RUNNER = Path(__file__).with_name("run_job.py")


def parse_schedule(schedule, custom):
    if schedule != "custom":
        if custom is not None:
            raise ValueError("--calendar-json is only valid with --schedule custom")
        return PRESETS[schedule]
    if custom is None:
        raise ValueError("custom schedule requires --calendar-json")
    try:
        entries = json.loads(custom)
    except json.JSONDecodeError as error:
        raise ValueError(f"invalid --calendar-json: {error}") from error
    if not isinstance(entries, list) or not entries or len(entries) > 168:
        raise ValueError("calendar must contain 1 to 168 entries")
    parsed = []
    for entry in entries:
        if not isinstance(entry, dict) or not {"Hour", "Minute"} <= entry.keys():
            raise ValueError("each calendar entry needs Hour and Minute")
        hour, minute = entry["Hour"], entry["Minute"]
        if type(hour) is not int or not 0 <= hour <= 23:
            raise ValueError(f"invalid calendar hour: {hour!r}")
        if type(minute) is not int or not 0 <= minute <= 59:
            raise ValueError(f"invalid calendar minute: {minute!r}")
        weekday = entry.get("Weekday")
        if weekday is not None and (type(weekday) is not int or not 0 <= weekday <= 6):
            raise ValueError(
                f"invalid weekday (use Monday=0 through Sunday=6): {weekday!r}"
            )
        if set(entry) - {"Hour", "Minute", "Weekday"}:
            raise ValueError("custom schedules support only Hour, Minute, and Weekday")
        parsed.append((hour, minute, weekday))
    if len(set(parsed)) != len(parsed):
        raise ValueError("calendar entries must be unique")
    return parsed


def platform_name(value):
    if value == "current":
        return {"darwin": "macos", "win32": "windows", "linux": "linux"}.get(
            sys.platform, sys.platform
        )
    return value


def xedoc_home():
    return (
        Path(os.environ.get("XEDOC_HOME", Path.home() / ".xedoc"))
        .expanduser()
        .resolve()
    )


def find_xedoc(home):
    name = "xedoc.exe" if os.name == "nt" else "xedoc"
    candidates = [
        home / "packages" / "standalone" / "current" / "bin" / name,
        home / "packages" / "standalone" / "current" / name,
    ]
    path_command = shutil.which(name)
    if path_command:
        candidates.append(Path(path_command))
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()
    raise ValueError(f"could not find {name}; install Xedoc or put it on PATH")


def calendar_label(entries):
    return ", ".join(
        f"{WEEKDAYS[weekday] + ' ' if weekday is not None else ''}{hour:02}:{minute:02}"
        for hour, minute, weekday in entries
    )


def launchd_plist(label, python, runner, config, cwd, entries, catch_up, logs):
    calendar = []
    for hour, minute, weekday in entries:
        item = {"Hour": hour, "Minute": minute}
        if weekday is not None:
            item["Weekday"] = weekday + 1
        calendar.append(item)
    return {
        "Label": label,
        "ProgramArguments": [str(python), str(runner), str(config)],
        "WorkingDirectory": str(cwd),
        "StartCalendarInterval": calendar,
        "RunAtLoad": catch_up == "daily",
        "StandardOutPath": str(logs / "stdout.log"),
        "StandardErrorPath": str(logs / "stderr.log"),
    }


def systemd_calendar(entries):
    values = []
    for hour, minute, weekday in entries:
        day = "*" if weekday is None else WEEKDAYS[weekday][:3]
        values.append(f"{day} *-*-* {hour:02}:{minute:02}:00")
    return "\n".join(f"OnCalendar={value}" for value in values)


def systemd_argument(value):
    value = str(value).replace("\\", "\\\\").replace('"', '\\"').replace(" ", "\\x20")
    return f'"{value.replace("$", "$$").replace("%", "%%")}"'


def windows_task_xml(label, python, runner, config, cwd, entries, catch_up):
    ns = "http://schemas.microsoft.com/windows/2004/02/mit/task"
    ET.register_namespace("", ns)

    def tag(name):
        return f"{{{ns}}}{name}"

    task = ET.Element(tag("Task"), {"version": "1.3"})
    ET.SubElement(task, tag("RegistrationInfo"))
    triggers = ET.SubElement(task, tag("Triggers"))
    for hour, minute, weekday in entries:
        trigger = ET.SubElement(triggers, tag("CalendarTrigger"))
        ET.SubElement(trigger, tag("Enabled")).text = "true"
        start = dt.datetime.now().replace(
            hour=hour, minute=minute, second=0, microsecond=0
        )
        ET.SubElement(trigger, tag("StartBoundary")).text = start.strftime(
            "%Y-%m-%dT%H:%M:%S"
        )
        schedule = ET.SubElement(
            trigger, tag("ScheduleByDay" if weekday is None else "ScheduleByWeek")
        )
        if weekday is None:
            ET.SubElement(schedule, tag("DaysInterval")).text = "1"
        else:
            ET.SubElement(schedule, tag("WeeksInterval")).text = "1"
            days = ET.SubElement(schedule, tag("DaysOfWeek"))
            ET.SubElement(days, tag(WEEKDAYS[weekday]))
    principals = ET.SubElement(task, tag("Principals"))
    principal = ET.SubElement(principals, tag("Principal"), {"id": "Author"})
    user_id = subprocess.run(
        ["whoami"], check=True, capture_output=True, text=True
    ).stdout.strip()
    if not user_id:
        raise ValueError("could not identify the current Windows user")
    ET.SubElement(principal, tag("UserId")).text = user_id
    ET.SubElement(principal, tag("LogonType")).text = "InteractiveToken"
    ET.SubElement(principal, tag("RunLevel")).text = "LeastPrivilege"
    settings = ET.SubElement(task, tag("Settings"))
    ET.SubElement(settings, tag("MultipleInstancesPolicy")).text = "IgnoreNew"
    ET.SubElement(settings, tag("StartWhenAvailable")).text = (
        "true" if catch_up == "daily" else "false"
    )
    ET.SubElement(settings, tag("ExecutionTimeLimit")).text = "PT0S"
    ET.SubElement(settings, tag("Enabled")).text = "true"
    ET.SubElement(settings, tag("Hidden")).text = "false"
    actions = ET.SubElement(task, tag("Actions"), {"Context": "Author"})
    exec_node = ET.SubElement(actions, tag("Exec"))
    ET.SubElement(exec_node, tag("Command")).text = str(python)
    ET.SubElement(exec_node, tag("Arguments")).text = f'"{runner}" "{config}"'
    ET.SubElement(exec_node, tag("WorkingDirectory")).text = str(cwd)
    return ET.tostring(task, encoding="unicode", xml_declaration=True)


def render(platform, label, python, runner, config, cwd, entries, catch_up, logs):
    if platform == "macos":
        return plistlib.dumps(
            launchd_plist(label, python, runner, config, cwd, entries, catch_up, logs),
            fmt=plistlib.FMT_XML,
            sort_keys=True,
        ).decode()
    if platform == "windows":
        return windows_task_xml(label, python, runner, config, cwd, entries, catch_up)
    if platform == "linux":
        persistent = "true" if catch_up == "daily" else "false"
        unit = (
            "[Unit]\nDescription=Scheduled Xedoc session task\n\n"
            "[Service]\nType=oneshot\n"
            f"WorkingDirectory={systemd_argument(cwd)}\n"
            f"ExecStart={systemd_argument(python)} {systemd_argument(runner)} "
            f"{systemd_argument(config)}\n"
        )
        timer = (
            "[Unit]\nDescription=Schedule for Xedoc session task\n\n[Timer]\n"
            f"{systemd_calendar(entries)}\nPersistent={persistent}\n"
            f"Unit={label}.service\n\n[Install]\nWantedBy=timers.target\n"
        )
        return f"--- {label}.service ---\n{unit}--- {label}.timer ---\n{timer}"
    raise ValueError(f"unsupported platform: {platform}")


def install(args):
    entries = parse_schedule(args.schedule, args.calendar_json)
    platform = platform_name(args.platform)
    if platform == "windows" and len(entries) > 48:
        raise ValueError("Windows Task Scheduler supports at most 48 schedule entries")
    catch_up = args.catch_up or ("daily" if len(entries) == 1 else "skip")
    if catch_up == "daily" and len(entries) != 1:
        raise ValueError(
            "--catch-up daily requires one daily time, optionally filtered by weekday"
        )
    if args.mode == "resume":
        session_id = os.environ.get("XEDOC_THREAD_ID", "")
        try:
            session_id = str(uuid.UUID(session_id))
        except ValueError as error:
            raise ValueError(
                "XEDOC_THREAD_ID must be a session UUID for resume mode"
            ) from error
    else:
        session_id = None
    cwd = Path(args.cwd).expanduser().resolve()
    if not cwd.is_dir():
        raise ValueError(f"working directory does not exist: {cwd}")
    if not args.task.strip():
        raise ValueError("recurring task cannot be empty")
    if (
        not args.name
        or not args.name[0].isalnum()
        or any(not (c.isalnum() or c == "-") for c in args.name)
    ):
        raise ValueError(
            "--name must start with a letter or digit and use only letters, digits, or hyphens"
        )
    if len(args.name) > 40:
        raise ValueError("--name must contain at most 40 characters")
    home = xedoc_home()
    xedoc = find_xedoc(home)
    python = Path(sys.executable).resolve()
    job_id = f"{args.name}-{uuid.uuid4().hex[:12]}"
    label = LABEL_PREFIX + job_id
    app_support = home / "scheduled-sessions" / label
    config = app_support / "job.json"
    runner = app_support / "run_job.py"
    logs = app_support / "logs"
    payload = {
        "mode": args.mode,
        "session_id": session_id,
        "cwd": str(cwd),
        "task": args.task.strip(),
        "schedule": [
            {"hour": hour, "minute": minute, "weekday": weekday}
            for hour, minute, weekday in entries
        ],
        "catch_up": catch_up,
        "xedoc": str(xedoc),
        "xedoc_home": str(home),
        "name": label,
    }
    manifest = render(
        platform, label, python, runner, config, cwd, entries, catch_up, logs
    )
    if args.dry_run:
        print(
            json.dumps(
                {
                    "platform": platform,
                    "label": label,
                    "schedule": calendar_label(entries),
                    "catch_up": catch_up,
                    "mode": args.mode,
                    "job": str(config),
                    "runner": str(runner),
                    "xedoc": str(xedoc),
                    "manifest": manifest,
                },
                indent=2,
            )
        )
        return
    if app_support.exists():
        raise ValueError(f"job directory already exists: {app_support}")
    app_support.mkdir(parents=True, mode=0o700)
    scheduler_files = []
    registration_attempted = False
    try:
        logs.mkdir(mode=0o700)
        config.write_text(json.dumps(payload, indent=2) + "\n")
        config.chmod(0o600)
        shutil.copyfile(RUNNER, runner)
        runner.chmod(0o700)
        if platform == "macos":
            agent_dir = Path.home() / "Library" / "LaunchAgents"
            agent_dir.mkdir(parents=True, exist_ok=True)
            agent = agent_dir / f"{label}.plist"
            if agent.exists():
                raise ValueError(f"scheduled job already exists: {agent}")
            agent.write_text(manifest)
            scheduler_files.append(agent)
            existing = subprocess.run(
                ["launchctl", "print", f"gui/{os.getuid()}/{label}"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )
            if existing.returncode == 0:
                raise ValueError(f"scheduled job already exists: {label}")
            registration_attempted = True
            subprocess.run(
                ["launchctl", "bootstrap", f"gui/{os.getuid()}", str(agent)], check=True
            )
            scheduler_path = str(agent)
        elif platform == "windows":
            task_file = app_support / "task.xml"
            task_file.write_text(manifest)
            scheduler_files.append(task_file)
            existing = subprocess.run(
                ["schtasks", "/Query", "/TN", label],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )
            if existing.returncode == 0:
                raise ValueError(f"scheduled job already exists: {label}")
            registration_attempted = True
            subprocess.run(
                ["schtasks", "/Create", "/TN", label, "/XML", str(task_file)],
                check=True,
            )
            scheduler_path = label
        else:
            unit_dir = Path.home() / ".config" / "systemd" / "user"
            unit_dir.mkdir(parents=True, exist_ok=True)
            service = unit_dir / f"{label}.service"
            timer = unit_dir / f"{label}.timer"
            if service.exists() or timer.exists():
                raise ValueError(f"scheduled job already exists: {timer}")
            service_text = manifest.split(f"--- {label}.service ---\n", 1)[1]
            timer_text = manifest.split(f"--- {label}.timer ---\n", 1)[1]
            service.write_text(service_text.split(f"--- {label}.timer ---\n", 1)[0])
            scheduler_files.append(service)
            timer.write_text(timer_text)
            scheduler_files.append(timer)
            subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
            registration_attempted = True
            subprocess.run(
                ["systemctl", "--user", "enable", "--now", f"{label}.timer"], check=True
            )
            scheduler_path = str(timer)
    except BaseException:
        try:
            if registration_attempted:
                if platform == "macos":
                    command = ["launchctl", "bootout", f"gui/{os.getuid()}/{label}"]
                elif platform == "windows":
                    command = ["schtasks", "/Delete", "/TN", label, "/F"]
                else:
                    command = [
                        "systemctl",
                        "--user",
                        "disable",
                        "--now",
                        f"{label}.timer",
                    ]
                try:
                    subprocess.run(
                        command,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        check=False,
                    )
                except OSError:
                    pass
            for path in scheduler_files:
                try:
                    path.unlink(missing_ok=True)
                except OSError:
                    pass
            if platform == "linux" and scheduler_files:
                try:
                    subprocess.run(
                        ["systemctl", "--user", "daemon-reload"],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        check=False,
                    )
                except OSError:
                    pass
        finally:
            shutil.rmtree(app_support, ignore_errors=True)
        raise
    print(
        json.dumps(
            {
                "label": label,
                "platform": platform,
                "schedule": calendar_label(entries),
                "catch_up": catch_up,
                "mode": args.mode,
                "job": str(config),
                "runner": str(runner),
                "scheduler": scheduler_path,
            },
            indent=2,
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--schedule", choices=(*PRESETS, "custom"), required=True)
    parser.add_argument("--calendar-json")
    parser.add_argument("--name", required=True)
    parser.add_argument("--task", required=True)
    parser.add_argument("--mode", choices=("resume", "fresh"), required=True)
    parser.add_argument("--cwd", default=os.getcwd())
    parser.add_argument("--catch-up", choices=("daily", "skip"))
    parser.add_argument(
        "--platform",
        choices=("current", "macos", "windows", "linux"),
        default="current",
    )
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    try:
        install(args)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Cannot schedule Xedoc session: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
