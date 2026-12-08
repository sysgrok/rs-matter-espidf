//! This module provides the ESP-IDF implementation of the Wifi and Thread Matter stacks.

use rs_matter::stack::network::Embedding;
use rs_matter::utils::init::{init, Init};

use crate::ble::EspBtpGattContext;
#[cfg(feature = "_matter-tcp")]
use crate::netif::EspMatterTcpBuffers;

#[cfg(all(
    esp_idf_comp_openthread_enabled,
    esp_idf_openthread_enabled,
    esp_idf_soc_ieee802154_supported,
    esp_idf_comp_vfs_enabled,
))]
pub use thread::*;

#[cfg(all(esp_idf_comp_esp_wifi_enabled, not(esp32h2)))]
pub use wifi::*;

#[cfg(all(
    esp_idf_comp_openthread_enabled,
    esp_idf_openthread_enabled,
    esp_idf_soc_ieee802154_supported,
    esp_idf_comp_vfs_enabled,
    esp_idf_comp_esp_wifi_enabled,
    not(esp32h2),
))]
pub use any::*;

#[cfg(all(
    esp_idf_comp_openthread_enabled,
    esp_idf_openthread_enabled,
    esp_idf_soc_ieee802154_supported,
    esp_idf_comp_vfs_enabled,
))]
mod thread;

#[cfg(all(esp_idf_comp_esp_wifi_enabled, not(esp32h2)))]
mod wifi;

#[cfg(all(
    esp_idf_comp_openthread_enabled,
    esp_idf_openthread_enabled,
    esp_idf_soc_ieee802154_supported,
    esp_idf_comp_vfs_enabled,
    esp_idf_comp_esp_wifi_enabled,
    not(esp32h2),
))]
mod any;

/// The context of the Wifi and Thread drivers, which the stack holds (see `EspThreadNetwork`,
/// `EspWifiNetwork` and `EspAnyNetwork`): that of the BLE GATT peripheral they commission over,
/// and with a `large-buffers-*` feature, the frame buffers of Matter over TCP.
pub struct EspWirelessContext {
    ble: EspBtpGattContext,
    tcp: EspTcpContext,
}

impl EspWirelessContext {
    /// Create a new instance of the `EspWirelessContext` type.
    #[allow(clippy::large_stack_frames)]
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            ble: EspBtpGattContext::new(),
            tcp: EspTcpContext::new(),
        }
    }

    /// Return an in-place initializer for the `EspWirelessContext` type.
    #[allow(clippy::large_stack_frames)]
    pub fn init() -> impl Init<Self> {
        init!(Self {
            ble <- EspBtpGattContext::init(),
            tcp <- EspTcpContext::init(),
        })
    }

    /// Return the context of the BLE GATT peripheral, e.g. for an `EspBtpGattPeripheral`
    /// that the user creates for a `PreexistingWireless` driver.
    pub const fn ble(&self) -> &EspBtpGattContext {
        &self.ble
    }
}

impl Default for EspWirelessContext {
    #[allow(clippy::large_stack_frames)]
    fn default() -> Self {
        Self::new()
    }
}

impl Embedding for EspWirelessContext {
    const INIT: Self = Self::new();

    fn init() -> impl Init<Self> {
        EspWirelessContext::init()
    }
}

/// The frame buffers of Matter over TCP, in the context of the Wifi and Thread drivers.
#[cfg(feature = "_matter-tcp")]
struct EspTcpContext {
    buffers: EspMatterTcpBuffers,
}

#[cfg(feature = "_matter-tcp")]
impl EspTcpContext {
    #[allow(clippy::large_stack_frames)]
    #[inline(always)]
    const fn new() -> Self {
        Self {
            buffers: EspMatterTcpBuffers::new(),
        }
    }

    #[allow(clippy::large_stack_frames)]
    fn init() -> impl Init<Self> {
        init!(Self {
            buffers <- EspMatterTcpBuffers::init(),
        })
    }
}

/// The frame buffers of Matter over TCP, in the context of the Wifi and Thread drivers.
#[cfg(not(feature = "_matter-tcp"))]
struct EspTcpContext {}

#[cfg(not(feature = "_matter-tcp"))]
impl EspTcpContext {
    const fn new() -> Self {
        Self {}
    }

    fn init() -> impl Init<Self> {
        init!(Self {})
    }
}

/// The GATT application ID of the BTP service. A Bluedroid notion; NimBLE has no equivalent.
#[cfg(esp_idf_bt_bluedroid_enabled)]
const GATTS_APP_ID: u16 = 0;
