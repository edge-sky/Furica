//! Session-independent task contracts and concurrent execution.
mod application;
mod domain;
mod ports;

pub use application::TaskScheduler;
pub use domain::{TaskSnapshot, TaskState};
pub use ports::{TaskCallback, TaskEvent, TaskRequest, TaskResult, TaskTools};
