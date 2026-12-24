//! Synchronous app/global file-based skill catalog and view lookup for Main tools.
use super::*;
use crate::{
    infrastructure::skills,
    memory::domain::{SkillSource, format_skill_view, merge_skill_catalog, parse_skill_lookup},
};

impl Router {
    pub(super) async fn skills_list(&self) -> Result<Value> {
        let data_dir = self.config_store.directory().to_owned();
        let global_dir = self.components.current().global_skills_dir.clone();
        tokio::task::spawn_blocking(move || {
            let (app, app_truncated) =
                skills::list_app_skills(&data_dir).unwrap_or_else(|_| (Vec::new(), false));
            let (global, global_truncated) = match global_dir {
                Some(ref dir) => {
                    skills::list_global_skills(dir).unwrap_or_else(|_| (Vec::new(), false))
                }
                None => (Vec::new(), false),
            };
            Ok(merge_skill_catalog(
                app,
                global,
                app_truncated || global_truncated,
            ))
        })
        .await
        .map_err(|_| Error::new("invalid_tool", "skills tool failed"))?
    }

    pub(super) async fn skill_view(&self, name: &str, source: Option<&str>) -> Result<Value> {
        let lookup = parse_skill_lookup(name, source)?;
        let data_dir = self.config_store.directory().to_owned();
        let global_dir = self.components.current().global_skills_dir.clone();
        tokio::task::spawn_blocking(move || match lookup.source {
            Some(SkillSource::App) => {
                let app = skills::read_app_skill(&data_dir, &lookup.normalized_name)?
                    .ok_or_else(|| Error::new("not_found", "skill does not exist"))?;
                let has_global = global_dir
                    .as_deref()
                    .and_then(|dir| skills::has_global_skill(dir, &lookup.normalized_name).ok())
                    .unwrap_or(false);
                Ok(format_skill_view(
                    app,
                    has_global.then_some(SkillSource::Global),
                ))
            }
            Some(SkillSource::Global) => {
                let global = global_dir
                    .as_deref()
                    .and_then(|dir| skills::read_global_skill(dir, &lookup.normalized_name).ok())
                    .flatten()
                    .ok_or_else(|| Error::new("not_found", "skill does not exist"))?;
                let has_app =
                    skills::has_app_skill(&data_dir, &lookup.normalized_name).unwrap_or(false);
                Ok(format_skill_view(
                    global,
                    has_app.then_some(SkillSource::App),
                ))
            }
            None => {
                if let Ok(Some(app)) = skills::read_app_skill(&data_dir, &lookup.normalized_name) {
                    let has_global = global_dir
                        .as_deref()
                        .and_then(|dir| skills::has_global_skill(dir, &lookup.normalized_name).ok())
                        .unwrap_or(false);
                    return Ok(format_skill_view(
                        app,
                        has_global.then_some(SkillSource::Global),
                    ));
                }
                let global = global_dir
                    .as_deref()
                    .and_then(|dir| skills::read_global_skill(dir, &lookup.normalized_name).ok())
                    .flatten()
                    .ok_or_else(|| Error::new("not_found", "skill does not exist"))?;
                Ok(format_skill_view(global, None))
            }
        })
        .await
        .map_err(|_| Error::new("invalid_tool", "skills tool failed"))?
    }
}
