//! What the OS says of the light of the display a window is on. Only Windows says, through DXGI and
//! the display configuration.

/// What the OS says of the light of the display a window is on, in nits
/// ([`Swapchain::display_light`](crate::Swapchain::display_light)). Each is `None` where it says
/// nothing, as every OS but Windows does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayLight {
    /// The brightest light the display shows, as DXGI reports it.
    pub peak: Option<f32>,
    /// What SDR's white shows at while the display shows HDR: the system's SDR content brightness.
    pub sdr_white: Option<f32>,
}

#[cfg(target_os = "windows")]
pub(crate) use dxgi::read;

#[cfg(target_os = "windows")]
mod dxgi {
    use std::num::NonZeroIsize;

    use tracing::debug;
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LUID};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, IDXGIFactory1, IDXGIOutput6,
    };
    use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::core::Interface;

    use super::DisplayLight;

    /// What Windows says of the light of the display the window `hwnd` is on. What it can't say is
    /// `None`, and why is logged.
    pub(crate) fn read(hwnd: NonZeroIsize) -> DisplayLight {
        let _zone = gg_core::zone!();
        // SAFETY: MonitorFromWindow takes any window handle, and answers the nearest monitor.
        let monitor =
            unsafe { MonitorFromWindow(HWND(hwnd.get() as *mut _), MONITOR_DEFAULTTONEAREST) };
        let (peak, device) = match output(monitor) {
            Ok(Some(output)) => output,
            Ok(None) => {
                debug!("No DXGI output is on the window's monitor");
                return DisplayLight::default();
            }
            Err(error) => {
                debug!("DXGI can't say the display's light: {error}");
                return DisplayLight::default();
            }
        };
        let sdr_white = match sdr_white_level(&device) {
            Ok(level) => level.map(nits_of_level),
            Err(code) => {
                debug!("The display configuration can't say SDR's white: error {code}");
                None
            }
        };
        let light = |nits: f32| (nits.is_finite() && nits > 0.0).then_some(nits);
        DisplayLight {
            peak: light(peak),
            sdr_white: sdr_white.and_then(light),
        }
    }

    /// The peak of the DXGI output on `monitor`, in nits, and its GDI device name. `None` if no
    /// output is on it.
    fn output(monitor: HMONITOR) -> windows::core::Result<Option<(f32, [u16; 32])>> {
        // SAFETY: it takes nothing but the interface's ID, which the type gives.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
        for adapter in 0.. {
            // SAFETY: an index past the last answers DXGI_ERROR_NOT_FOUND.
            let adapter = match unsafe { factory.EnumAdapters1(adapter) } {
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                adapter => adapter?,
            };
            for output in 0.. {
                // SAFETY: as for the adapters.
                let output = match unsafe { adapter.EnumOutputs(output) } {
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    output => output?,
                };
                // Windows 10 1803 and later have IDXGIOutput6.
                // SAFETY: GetDesc1 takes nothing, and the output is live.
                let desc = unsafe { output.cast::<IDXGIOutput6>()?.GetDesc1() }?;
                if desc.Monitor == monitor {
                    return Ok(Some((desc.MaxLuminance, desc.DeviceName)));
                }
            }
        }
        Ok(None)
    }

    /// The SDR white level of the active display whose GDI device name is `device`. `None` if none
    /// has that name. Fails with a Win32 error code.
    fn sdr_white_level(device: &[u16; 32]) -> Result<Option<u32>, u32> {
        let flags = QDC_ONLY_ACTIVE_PATHS;
        let (mut path_count, mut mode_count) = (0, 0);
        // SAFETY: both point to u32s.
        let sized = unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
        if sized != ERROR_SUCCESS {
            return Err(sized.0);
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        // SAFETY: each array holds as many as its count says.
        let queried = unsafe {
            QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if queried != ERROR_SUCCESS {
            return Err(queried.0);
        }
        paths.truncate(path_count as usize);
        for path in &paths {
            let (adapter, id) = (path.sourceInfo.adapterId, path.sourceInfo.id);
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    adapter,
                    id,
                ),
                viewGdiDeviceName: [0; 32],
            };
            // SAFETY: the header opens a packet of the type and size it says.
            asked(unsafe { DisplayConfigGetDeviceInfo(&mut source.header) })?;
            if named(&source.viewGdiDeviceName) != named(device) {
                continue;
            }
            let (adapter, id) = (path.targetInfo.adapterId, path.targetInfo.id);
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: header::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    adapter,
                    id,
                ),
                SDRWhiteLevel: 0,
            };
            // SAFETY: as for the source's name.
            asked(unsafe { DisplayConfigGetDeviceInfo(&mut white.header) })?;
            return Ok(Some(white.SDRWhiteLevel));
        }
        Ok(None)
    }

    /// The header of a packet `T` that asks `kind` of the display configuration.
    fn header<T>(
        kind: DISPLAYCONFIG_DEVICE_INFO_TYPE,
        adapter: LUID,
        id: u32,
    ) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: kind,
            size: size_of::<T>() as u32,
            adapterId: adapter,
            id,
        }
    }

    /// What DisplayConfigGetDeviceInfo answered, as a Win32 error code.
    fn asked(status: i32) -> Result<(), u32> {
        match status {
            0 => Ok(()),
            code => Err(code as u32),
        }
    }

    /// A device's name up to its terminating zero.
    fn named(name: &[u16; 32]) -> &[u16] {
        let end = name.iter().position(|&unit| unit == 0);
        &name[..end.unwrap_or(name.len())]
    }

    /// An SDR white level's nits: the display configuration's 1,000 is 80.
    fn nits_of_level(level: u32) -> f32 {
        level as f32 / 1_000.0 * 80.0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The display configuration's levels are thousandths of 80 nits, and names end at a zero.
        #[test]
        fn sdr_white_levels_and_names_read_as_windows_writes_them() {
            assert_eq!(nits_of_level(1_000), 80.0);
            assert_eq!(nits_of_level(3_000), 240.0);
            let mut name = [0; 32];
            name[..3].copy_from_slice(&[68, 73, 83]);
            assert_eq!(named(&name), [68, 73, 83]);
            assert_eq!(named(&[68; 32]).len(), 32);
        }
    }
}
