//! Existing configuration entry point; construction belongs to the prompts module.
pub use crate::prompts::render_system;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn replacement_preserves_multiline_text_and_does_not_expand_values() {
        let workspace = Path::new("/projects/{{language}}/项目");
        let timezone = crate::prompts::application::timezone_label();
        assert_eq!(
            render_system(
                "语言：{{ language }}\n时区：{{timezone}}\n目录：{{workspace}}\nJSON: {\"ok\": true}",
                workspace,
                1024,
            ).unwrap(),
            format!("语言：简体中文\n时区：{timezone}\n目录：{}\nJSON: {{\"ok\": true}}", workspace.display())
        );
    }

    #[test]
    fn invalid_templates_and_rendered_byte_overflow_are_rejected() {
        for template in ["{{unknown}}", "{{language", "  \n"] {
            assert_eq!(
                render_system(template, Path::new("/work"), 1024)
                    .unwrap_err()
                    .code,
                "invalid_system_prompt"
            );
        }
        assert_eq!(
            render_system("{{language}}", Path::new("/work"), 5)
                .unwrap_err()
                .code,
            "system_prompt_too_large"
        );
    }
}
