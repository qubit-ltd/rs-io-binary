// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::io::Error;
use std::io::Result;
use std::io::Write;

/// Counts write attempts and rejects every nonempty payload without accepting
/// bytes.
pub(crate) struct CountedWriteErrorOutput {
    pub(crate) write_count: usize,
}

impl CountedWriteErrorOutput {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self { write_count: 0 }
    }
}

impl Write for CountedWriteErrorOutput {
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.write_count += 1;
        Err(Error::other("scripted payload write failure"))
    }

    fn flush(&mut self) -> Result<()> {
        Err(Error::other("scripted flush failure"))
    }
}

/// Accepts a fixed byte budget, then fails every subsequent nonempty write.
pub(crate) struct PrefixErrorOutput {
    bytes: Vec<u8>,
    limit: usize,
}

impl PrefixErrorOutput {
    #[must_use]
    #[inline]
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    #[must_use]
    #[inline]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Write for PrefixErrorOutput {
    fn write(&mut self, bytes: &[u8]) -> Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let remaining = self.limit.saturating_sub(self.bytes.len());
        if remaining == 0 {
            return Err(Error::other("scripted payload write failure"));
        }
        let accepted = remaining.min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..accepted]);
        Ok(accepted)
    }

    #[inline]
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
