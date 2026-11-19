//! KUI's renderer.
//!
//! The drawing thread takes a [`kui_records::FrameDelta`], copies its record
//! bytes into GPU slabs and draws every kind by vertex pulling from those
//! slabs into a retained target.
//!
//! `unsafe` is denied crate-wide; only the mapped-upload module allows it.

#![deny(unsafe_code)]
