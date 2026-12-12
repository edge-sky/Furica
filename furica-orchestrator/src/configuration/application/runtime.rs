//! Validate orchestrator-assembled runtime parameters before handing them to Executor.
use crate::{Error, Result};
use furica_executor::conversation::{AgentBinding, AgentLimits};
use std::{collections::HashSet, time::Duration};

pub fn validate_agent_limits(limits: &AgentLimits) -> Result<()> {
    use super::validation::ensure;
    ensure(
        (1..=64).contains(&limits.max_agent_connections),
        "limits.max_agent_connections",
        "ACP 最大并发连接数须为 1–64。",
    )?;
    ensure(
        (1..=1024).contains(&limits.max_runs),
        "limits.max_runs",
        "ACP 最大运行数须为 1–1024。",
    )?;
    ensure(
        !limits.question_timeout.is_zero()
            && limits.question_timeout <= Duration::from_secs(86_400),
        "limits.question_timeout_ms",
        "ACP 问题等待须大于 0 且不超过 86400000 毫秒。",
    )?;
    Ok(())
}

pub fn validate_agents(agents: &[AgentBinding], limits: &AgentLimits) -> Result<()> {
    if agents.is_empty() {
        return Ok(());
    }
    validate_agent_limits(limits)?;
    let mut ids = HashSet::new();
    for agent in agents {
        if agent.id.trim().is_empty() || !ids.insert(&agent.id) || agent.workspaces.is_empty() {
            return Err(Error::config());
        }
        let mut workspaces = HashSet::new();
        for workspace in &agent.workspaces {
            if workspace.id.trim().is_empty()
                || !workspaces.insert(&workspace.id)
                || !workspace.path.is_absolute()
            {
                return Err(Error::config());
            }
        }
    }
    Ok(())
}
