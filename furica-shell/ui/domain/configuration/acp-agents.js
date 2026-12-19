// Agent IDs also identify the connection used to retrieve a run's history.
export function manualName(id) {
  return id?.replace(/^manual:[0-9a-f]{32}:/, "");
}

export function registryRelease(config) {
  const id = config.agent_id.match(/^registry:([a-z][a-z0-9-]*)(?::[0-9a-f]{32})?$/)?.[1];
  if (!id) return;
  const match = config.command.match(/\/acp-agents\/([^/]+)\/(\d+\.\d+\.\d+)\/launch$/);
  if (match?.[1] === id) return { id, version: match[2] };
}

export function newer(version, installed) {
  const current = installed.split(".").map(Number);
  for (const [i, part] of version.split(".").entries()) {
    if (+part !== current[i]) return +part > current[i];
  }
  return false;
}
