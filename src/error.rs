//! This module provides error conversion functions for the ESP IDF Matter stack.

use esp_idf_svc::sys::{
    EspError, ESP_ERR_NVS_INVALID_LENGTH, ESP_ERR_NVS_NOT_ENOUGH_SPACE, ESP_ERR_NVS_VALUE_TOO_LONG,
};

use rs_matter::error::{Error, ErrorCode};
use rs_matter::persist::{PersistError, PersistErrorCode};

/// Converts an ESP network error to an `rs-matter` error
pub fn to_net_error(err: EspError) -> Error {
    // TODO: The `rs-matter` error code is too generic
    log::error!("Network error: {err}");
    ErrorCode::NoNetworkInterface.into()
}

/// Converts an ESP persistence error to an `rs-matter` persistence error
pub fn to_persist_error(err: EspError) -> PersistError {
    log::error!("Persistence error: {err}");

    match err.code() {
        ESP_ERR_NVS_NOT_ENOUGH_SPACE | ESP_ERR_NVS_VALUE_TOO_LONG => {
            PersistErrorCode::NoSpace.into()
        }
        ESP_ERR_NVS_INVALID_LENGTH => PersistErrorCode::BufferTooSmall.into(),
        _ => PersistErrorCode::Io.into(),
    }
}
