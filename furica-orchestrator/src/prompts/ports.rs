use crate::Result;

/// Constructs prompt text from values prepared by the context-assembly caller.
pub trait PromptStrategy {
    /// Return the complete prompt, rejecting invalid content or a byte-limit overflow.
    fn build(&self, variables: &[(&str, &str)], max_bytes: usize) -> Result<String>;
}
