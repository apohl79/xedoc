"""Bounded, host-owned workspace and project selectors for paired devices."""

import re
from pathlib import Path

from .errors import BrokerError


def normalize_scope(value):
    if value is None:
        return None
    if not isinstance(value, dict) or set(value) != {"workspaces", "projects"}:
        raise ValueError("Expected workspace and project pairing scope")
    workspaces, projects = value["workspaces"], value["projects"]
    if (
        not isinstance(workspaces, list) or len(workspaces) > 128
        or not isinstance(projects, dict) or len(projects) > 128
    ):
        raise ValueError("Pairing scope exceeds workspace limit")
    identifiers = [*workspaces, *projects]
    if any(
        not isinstance(key, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", key)
        for key in identifiers
    ):
        raise ValueError("Invalid scope workspace")
    if len(set(identifiers)) > 128:
        raise ValueError("Pairing scope exceeds workspace limit")
    selected = {}
    count = 0
    for workspace, names in projects.items():
        if not isinstance(names, list):
            raise ValueError("Expected scope project names")
        count += len(names)
        if count > 512:
            raise ValueError("Pairing scope exceeds project limit")
        if any(
            not isinstance(name, str) or not name.strip() or len(name) > 255
            or name.startswith(".") or "/" in name or "\\" in name
            or any(ord(char) < 32 for char in name)
            for name in names
        ):
            raise ValueError("Invalid scope project name")
        if names and workspace not in workspaces:
            selected[workspace] = sorted(set(names))
    result = {"workspaces": sorted(set(workspaces)), "projects": dict(sorted(selected.items()))}
    if not result["workspaces"] and not result["projects"]:
        raise ValueError("Select at least one workspace or project")
    return result


def scope_workspaces(scope):
    return set(scope["workspaces"]) | set(scope["projects"])


def allows_project(scope, workspace_id, project_name):
    return scope is None or (
        workspace_id in scope["workspaces"]
        or project_name in scope["projects"].get(workspace_id, [])
    )


def project_allowed(scope, service, workspace_id, project_name):
    if scope is None:
        return True
    if not allows_project(scope, workspace_id, project_name):
        return False
    try:
        roots, _ = service._config()
        project = service._project_path(workspace_id, project_name)
        relative = project.relative_to(Path(roots[workspace_id]).resolve())
        return bool(relative.parts) and allows_project(scope, workspace_id, relative.parts[0])
    except (BrokerError, KeyError, OSError, RuntimeError, ValueError):
        return False


def require_project(account, workspace_id, project_name, *, service=None):
    scope = account.get("scope")
    if not (
        project_allowed(scope, service, workspace_id, project_name) if service
        else allows_project(scope, workspace_id, project_name)
    ):
        raise PermissionError("Project access denied by pairing scope")


def scope_choices(service):
    choices = []
    count = 0
    for workspace in service.snapshot()["workspaces"][:128]:
        projects = service.projects(workspace["workspaceId"])[:max(0, 512 - count)]
        count += len(projects)
        choices.append({
            "workspaceId": workspace["workspaceId"],
            "projects": [{"name": project["name"]} for project in projects],
        })
    return choices
