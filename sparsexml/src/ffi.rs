//! The part of `csrc/sparsexml.h` the wrapper uses.

use std::ffi::{c_char, c_uchar, c_void};

pub const CONTINUE: c_uchar = 0x00;
pub const STOP: c_uchar = 0x01;
pub const COMPLETE: c_uchar = 0x02;
pub const INTERRUPTED: c_uchar = 0x03;
pub const ERROR_INVALID_ENTITY: c_uchar = 0x04;
pub const ERROR_MALFORMED_XML: c_uchar = 0x06;

#[repr(C)]
pub struct SXMLExplorer {
    _opaque: [u8; 0],
}

pub type Callback = unsafe extern "C" fn(*mut SXMLExplorer, *mut c_char) -> c_uchar;

extern "C" {
    pub fn sxml_make_explorer() -> *mut SXMLExplorer;
    pub fn sxml_destroy_explorer(ex: *mut SXMLExplorer);
    pub fn sxml_is_truncated(ex: *mut SXMLExplorer) -> c_uchar;
    pub fn sxml_register_func(
        ex: *mut SXMLExplorer,
        tag: Option<Callback>,
        content: Option<Callback>,
        attribute_key: Option<Callback>,
        attribute_value: Option<Callback>,
    );
    pub fn sxml_set_user_data(ex: *mut SXMLExplorer, data: *mut c_void);
    pub fn sxml_get_user_data(ex: *mut SXMLExplorer) -> *mut c_void;
    pub fn sxml_enable_entity_processing(ex: *mut SXMLExplorer, enable: c_uchar);
    pub fn sxml_enable_extended_entities(ex: *mut SXMLExplorer, enable: c_uchar);
    pub fn sxml_enable_numeric_entities(ex: *mut SXMLExplorer, enable: c_uchar);
    pub fn sxml_run_explorer(ex: *mut SXMLExplorer, xml: *const c_char) -> c_uchar;
    pub fn sxml_finish(ex: *mut SXMLExplorer) -> c_uchar;
}
