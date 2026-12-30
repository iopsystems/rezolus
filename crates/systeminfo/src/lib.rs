//! Gather a comprehensive description of the current system.
//!

#[macro_use]
extern crate serde;

#[macro_use]
extern crate log;

mod error;
pub mod hwinfo;
pub mod storage;
pub mod summary;

pub use crate::error::{Error, Result};
pub use crate::summary::{
    summary, BlockDeviceSummary, CacheSummary, CpuTopologyEntry, GpuSummary, MountSummary,
    NicSummary, PartitionSummary, SystemSummary,
};

/// Read the [`SystemInfo`] for the current system.
pub fn systeminfo() -> Result<SystemInfo> {
    SystemInfo::new()
}

#[non_exhaustive]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemInfo {
    pub hwinfo: crate::hwinfo::HwInfo,
}

impl SystemInfo {
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwinfo: crate::hwinfo::HwInfo::new()?,
        })
    }
}
