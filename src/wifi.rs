//! This module provides the ESP-IDF Wifi implementation of the Matter `NetCtl`, `NetChangeNotif`, `WirelessDiag`, and `WifiDiag` traits.

use core::cell::Cell;
use core::pin::pin;
use core::time::Duration;

extern crate alloc;

use alloc::sync::Arc;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::task::embassy_sync::EspRawMutex;
use esp_idf_svc::handle::RawHandle as _;
use esp_idf_svc::netif::EspNetif;
use esp_idf_svc::sys::{esp, wifi_err_reason_t_WIFI_REASON_ASSOC_LEAVE, EspError};
use esp_idf_svc::wifi::{
    AccessPointInfo, AsyncWifi, AuthMethod, ClientConfiguration, Configuration::Client, EspWifi,
    PhyMode, WifiEvent,
};

use log::{info, warn};
use rs_matter::dm::clusters::decl::general_diagnostics::InterfaceTypeEnum;
use rs_matter::dm::clusters::net_comm::{
    NetCtl, NetCtlError, NetworkScanInfo, NetworkType, WirelessCreds,
};
use rs_matter::dm::clusters::net_comm::{WiFiBandEnum, WiFiSecurityBitmap};
use rs_matter::dm::clusters::wifi_diag::{
    SecurityTypeEnum, WiFiVersionEnum, WifiDiag, WirelessDiag,
};
use rs_matter::dm::networks::NetChangeNotif;
use rs_matter::error::{Error, ErrorCode};
use rs_matter::tlv::Nullable;
use rs_matter::utils::futures::{select, Either};
use rs_matter::utils::sync::blocking::Mutex;
use rs_matter::utils::sync::{IfMutex, Notification};

use crate::error::to_net_error;
use crate::netif::{self, EspNetifAccess};

/// This type provides the ESP-IDF Wifi implementation of the Matter `NetCtl`, `NetChangeNotif`, `WirelessDiag`, and `WifiDiag` traits
pub struct EspMatterWifiCtl<'a> {
    wifi: IfMutex<AsyncWifi<EspWifi<'a>>, EspRawMutex>,
    operational: Mutex<Cell<bool>, EspRawMutex>,
    sysloop: EspSystemEventLoop,
}

impl<'a> EspMatterWifiCtl<'a> {
    /// Create a new instance of the `EspMatterWifiCtl` type.
    pub const fn new(wifi: AsyncWifi<EspWifi<'a>>, sysloop: EspSystemEventLoop) -> Self {
        Self {
            wifi: IfMutex::new(wifi),
            operational: Mutex::new(Cell::new(false)),
            sysloop,
        }
    }

    /// Fetch whether the Wifi interface is operational (i.e. connected and has IPv6 and Ipv4 addresses).
    fn fetch_is_operational(wifi: &EspWifi<'_>) -> Result<bool, EspError> {
        let netif = wifi.sta_netif();
        let l2_connected = wifi.is_connected().unwrap_or(false);

        netif::utils::get_netif_conf(netif, InterfaceTypeEnum::WiFi, |info| {
            Ok(netif::utils::info_is_operational(l2_connected, info))
        })
    }

    /// The AP the station is associated with.
    ///
    /// `None` if not associated, or while a scan or a connect holds the Wifi driver.
    fn ap_info(&self) -> Option<AccessPointInfo> {
        self.wifi.try_lock().ok()?.wifi().get_ap_info().ok()
    }

    /// Connect with the configuration set, until the station is connected or the Wifi driver
    /// reports that it could not, rather than until the timeout of `AsyncWifi::connect` (15 s)
    async fn connect_with_config(
        wifi: &mut AsyncWifi<EspWifi<'_>>,
        sysloop: &EspSystemEventLoop,
    ) -> Result<(), NetCtlError> {
        let failed = Arc::new(Notification::<CriticalSectionRawMutex>::new());

        let _subscription = {
            let failed = failed.clone();

            sysloop.subscribe::<WifiEvent, _>(move |event| {
                // Any disconnect but the one asked for (`ASSOC_LEAVE`) ends the attempt
                if let WifiEvent::StaDisconnected(info) = event {
                    if info.reason() != wifi_err_reason_t_WIFI_REASON_ASSOC_LEAVE as u16 {
                        warn!("Wifi connect failed, reason {}", info.reason());

                        failed.notify();
                    }
                }
            })
        }
        .map_err(to_net_error)?;

        let mut connect = pin!(wifi.connect());
        let mut failed = pin!(failed.wait());

        match select(&mut connect, &mut failed).await {
            Either::First(Ok(())) => Ok(()),
            _ => Err(NetCtlError::OtherConnectionFailure),
        }
    }
}

impl NetCtl for EspMatterWifiCtl<'_> {
    fn net_type(&self) -> NetworkType {
        NetworkType::Wifi
    }

    async fn scan<F>(&self, network: Option<&[u8]>, mut f: F) -> Result<(), NetCtlError>
    where
        F: FnMut(&NetworkScanInfo) -> Result<(), Error>,
    {
        let mut wifi = self.wifi.lock().await;

        if !wifi.is_started().map_err(to_net_error)? {
            wifi.start().await.map_err(to_net_error)?;
        }

        for ap in wifi.scan().await.map_err(to_net_error)? {
            if network
                .map(|network| ap.ssid.as_bytes() == network)
                .unwrap_or(true)
            {
                f(&NetworkScanInfo::Wifi {
                    security: if let Some(auth_method) = ap.auth_method {
                        match auth_method {
                            AuthMethod::None => WiFiSecurityBitmap::UNENCRYPTED,
                            AuthMethod::WEP => WiFiSecurityBitmap::WEP,
                            AuthMethod::WPA => WiFiSecurityBitmap::WPA_PERSONAL,
                            AuthMethod::WPA2Personal => WiFiSecurityBitmap::WPA_2_PERSONAL,
                            AuthMethod::WPAWPA2Personal => {
                                WiFiSecurityBitmap::WPA_PERSONAL
                                    | WiFiSecurityBitmap::WPA_2_PERSONAL
                            }
                            AuthMethod::WPA3Personal => WiFiSecurityBitmap::WPA_3_PERSONAL,
                            AuthMethod::WPA2WPA3Personal => {
                                WiFiSecurityBitmap::WPA_2_PERSONAL
                                    | WiFiSecurityBitmap::WPA_3_PERSONAL
                            }
                            _ => WiFiSecurityBitmap::empty(),
                        }
                    } else {
                        WiFiSecurityBitmap::empty()
                    },
                    ssid: ap.ssid.as_bytes(),
                    bssid: &ap.bssid,
                    channel: ap.channel as _,
                    band: WiFiBandEnum::V2G4,
                    rssi: ap.signal_strength,
                })?;
            }
        }

        Ok(())
    }

    async fn connect(&self, creds: &WirelessCreds<'_>) -> Result<(), NetCtlError> {
        let WirelessCreds::Wifi { ssid, pass } = creds else {
            return Err(NetCtlError::Other(ErrorCode::InvalidData.into()));
        };

        let mut wifi = self.wifi.lock().await;

        let mut result = Ok(());

        let mut conf = Client(ClientConfiguration {
            ssid: core::str::from_utf8(ssid)
                .map_err(to_net_constr_error)?
                .try_into()
                .map_err(to_net_constr_error)?,
            password: core::str::from_utf8(pass)
                .map_err(to_net_constr_error)?
                .try_into()
                .map_err(to_net_constr_error)?,
            auth_method: AuthMethod::None,
            ..Default::default()
        });

        // `auth_method` is the weakest security accepted, so `WPA2Personal` covers WPA3 too
        for auth_method in [AuthMethod::WPA2Personal, AuthMethod::WPA, AuthMethod::WEP] {
            let _ = wifi.disconnect().await;

            conf.as_client_conf_mut().auth_method = auth_method;
            wifi.set_configuration(&conf).map_err(to_net_error)?;

            if !wifi.is_started().map_err(to_net_error)? {
                wifi.start().await.map_err(to_net_error)?;
            }

            result = Self::connect_with_config(&mut wifi, &self.sysloop).await;

            if result.is_ok() {
                break;
            }
        }

        result?;

        // Matter needs an IPv6 address to work
        esp!(unsafe {
            esp_idf_svc::sys::esp_netif_create_ip6_linklocal(wifi.wifi().sta_netif().handle() as _)
        })
        .map_err(to_net_error)?;

        // Wait not just for the wireless interface to come up, but also for the
        // IP addresses to be assigned.
        let result = wifi
            .ip_wait_while(
                |wifi| Self::fetch_is_operational(wifi.wifi()).map(|op| !op),
                Some(Duration::from_secs(20)),
            )
            .await
            .map_err(|_| NetCtlError::IpBindFailed);

        match result {
            Ok(()) => {
                self.operational.lock(|operational| {
                    info!(
                        "Wifi operational state updated: {} -> {}",
                        operational.get(),
                        true
                    );

                    operational.set(true)
                });

                Ok(())
            }
            Err(e) => {
                let _ = wifi.disconnect().await;

                Err(e)
            }
        }
    }
}

impl NetChangeNotif for EspMatterWifiCtl<'_> {
    async fn wait_changed(&self) {
        let fetch_operational = || async {
            let wifi = self.wifi.lock().await;
            let new_operational = Self::fetch_is_operational(wifi.wifi()).unwrap_or(false);

            self.operational.lock(|operational| {
                if operational.get() != new_operational {
                    warn!(
                        "Wifi operational state changed: {} -> {}",
                        operational.get(),
                        new_operational
                    );

                    operational.set(new_operational);

                    true
                } else {
                    false
                }
            })
        };

        loop {
            if fetch_operational().await {
                break;
            }

            let _ = netif::utils::wait_any_conf_change(&self.sysloop).await;
        }
    }
}

impl WirelessDiag for EspMatterWifiCtl<'_> {
    fn connected(&self) -> Result<bool, Error> {
        Ok(self.operational.lock(|operational| operational.get()))
    }
}

impl WifiDiag for EspMatterWifiCtl<'_> {
    fn bssid(&self, f: &mut dyn FnMut(Option<&[u8]>) -> Result<(), Error>) -> Result<(), Error> {
        let ap_info = self.ap_info();

        f(ap_info.as_ref().map(|ap_info| ap_info.bssid.as_slice()))
    }

    fn security_type(&self) -> Result<Nullable<SecurityTypeEnum>, Error> {
        let Some(ap_info) = self.ap_info() else {
            return Ok(Nullable::none());
        };

        // Mixed modes do not tell which of the two is in use
        let security_type = match ap_info.auth_method {
            Some(AuthMethod::None) => SecurityTypeEnum::None,
            Some(AuthMethod::WEP) => SecurityTypeEnum::WEP,
            Some(AuthMethod::WPA) => SecurityTypeEnum::WPA,
            Some(AuthMethod::WPA2Personal) => SecurityTypeEnum::WPA2,
            Some(AuthMethod::WPA3Personal) => SecurityTypeEnum::WPA3,
            _ => SecurityTypeEnum::Unspecified,
        };

        Ok(Nullable::some(security_type))
    }

    fn wi_fi_version(&self) -> Result<Nullable<WiFiVersionEnum>, Error> {
        let Ok(wifi) = self.wifi.try_lock() else {
            return Ok(Nullable::none());
        };

        let version = match wifi.wifi().get_negotiated_phy_mode() {
            Ok(PhyMode::B) => Some(WiFiVersionEnum::B),
            Ok(PhyMode::G) => Some(WiFiVersionEnum::G),
            Ok(PhyMode::A) => Some(WiFiVersionEnum::A),
            Ok(PhyMode::Ht20 | PhyMode::Ht40) => Some(WiFiVersionEnum::N),
            Ok(PhyMode::Vht20) => Some(WiFiVersionEnum::Ac),
            Ok(PhyMode::He20) => Some(WiFiVersionEnum::Ax),
            // Espressif-proprietary Low Rate has no Matter equivalent
            Ok(PhyMode::LowRate) | Err(_) => None,
        };

        Ok(version.map(Nullable::some).unwrap_or(Nullable::none()))
    }

    fn channel_number(&self) -> Result<Nullable<u16>, Error> {
        Ok(self
            .ap_info()
            .map(|ap_info| Nullable::some(ap_info.channel as _))
            .unwrap_or(Nullable::none()))
    }

    fn rssi(&self) -> Result<Nullable<i8>, Error> {
        Ok(self
            .ap_info()
            .map(|ap_info| Nullable::some(ap_info.signal_strength))
            .unwrap_or(Nullable::none()))
    }
}

impl EspNetifAccess for EspMatterWifiCtl<'_> {
    async fn access<F, R>(&self, f: F) -> Result<R, EspError>
    where
        F: FnOnce(&EspNetif, bool) -> Result<R, EspError>,
    {
        let wifi = self.wifi.lock().await;

        f(
            wifi.wifi().sta_netif(),
            wifi.is_connected().unwrap_or(false),
        )
    }
}

fn to_net_constr_error<E>(_err: E) -> NetCtlError {
    NetCtlError::Other(ErrorCode::ConstraintError.into())
}
