//! Requested sensor timings, restored when the stream ends or setup fails.

use std::fs::File;
use std::io;
use std::sync::Arc;

use crate::camera::{Bayer, Camera};
use crate::media::Graph;
use crate::proto::StreamConfig;
use crate::v4l2::{self, Range, cid};

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}

/// Round the requested frame length upward to a supported VBLANK value.
/// Never exceed the requested rate, except for a 0.5% nominal-clock tolerance.
fn blanking(height: u32, hts: u64, pixel_rate: u64, fps: u32, range: Range) -> io::Result<i32> {
    if height == 0
        || hts == 0
        || pixel_rate == 0
        || fps == 0
        || fps > 240
        || range.min < 0
        || range.max < range.min
        || range.step <= 0
    {
        return Err(invalid("invalid stream timing"));
    }
    let shortest = u64::from(height) + range.min as u64;
    if u128::from(pixel_rate) * 1000
        < u128::from(hts) * u128::from(shortest) * u128::from(fps) * 995
    {
        return Err(invalid("sensor mode cannot reach the requested frame rate"));
    }
    let frame = u128::from(pixel_rate).div_ceil(u128::from(hts) * u128::from(fps));
    let wanted = frame
        .saturating_sub(u128::from(height))
        .max(range.min as u128);
    let steps = (wanted - range.min as u128).div_ceil(range.step as u128);
    let value = range.min as u128 + steps * range.step as u128;
    if value > range.max as u128 {
        return Err(invalid(
            "requested frame rate exceeds the sensor frame length",
        ));
    }
    i32::try_from(value).map_err(|_| invalid("frame length is too large"))
}

/// Readout modes may change the colour phase even without changing the mount.
/// Use the format the sensor returned, before configuring the receiver or ISP.
fn mode_bayer(format: &v4l2::MbusFormat, config: StreamConfig) -> io::Result<Bayer> {
    if (format.width, format.height) != (config.width, config.height) {
        return Err(invalid("sensor does not provide the requested stream size"));
    }
    Bayer::from_code(format.code).ok_or_else(|| invalid("unsupported sensor colour format"))
}

/// Owns restoration independently of the capture device, including open errors.
/// Drop this only after STREAMOFF and after releasing capture buffers.
pub struct ModeGuard {
    sensor: File,
    native: Arc<Camera>,
    previous_format: v4l2::MbusFormat,
    vblank: i32,
    exposure: i32,
}

impl ModeGuard {
    pub fn configure(native: Arc<Camera>, config: StreamConfig) -> io::Result<(Arc<Camera>, Self)> {
        if !config.valid() {
            return Err(invalid("invalid stream configuration"));
        }
        let graph = Graph::open(&native.media)?;
        let sensor = graph.node(&native.entity)?;
        let vblank = v4l2::value(&sensor, cid::VBLANK)? as i32;
        let exposure = v4l2::value(&sensor, cid::EXPOSURE)? as i32;
        let previous_format = v4l2::subdev_format(&sensor, 0)?;
        let guard = Self {
            sensor,
            native: native.clone(),
            previous_format,
            vblank,
            exposure,
        };
        v4l2::set_subdev_format(
            &guard.sensor,
            0,
            config.width,
            config.height,
            native.bayer.mbus_code(),
        )?;
        let format = v4l2::subdev_format(&guard.sensor, 0)?;
        let bayer = mode_bayer(&format, config)?;
        let hblank = v4l2::value(&guard.sensor, cid::HBLANK)?;
        let pixel_rate = v4l2::value(&guard.sensor, cid::PIXEL_RATE)?;
        if hblank < 0 || pixel_rate <= 0 {
            return Err(invalid("sensor has invalid timing controls"));
        }
        let hts = u64::from(format.width) + hblank as u64;
        let range = v4l2::range(&guard.sensor, cid::VBLANK)?;
        let vb = blanking(format.height, hts, pixel_rate as u64, config.fps, range)?;
        let exposure_range = v4l2::range(&guard.sensor, cid::EXPOSURE)?;
        v4l2::set(&guard.sensor, cid::EXPOSURE, exposure_range.min as i32)?;
        v4l2::set(&guard.sensor, cid::VBLANK, vb)?;
        let exposure_range = v4l2::range(&guard.sensor, cid::EXPOSURE)?;
        let mut camera = (*native).clone();
        camera.bayer = bayer;
        camera.width = format.width;
        camera.height = format.height;
        camera.line_us = hts as f32 / pixel_rate as f32 * 1e6;
        camera.min_lines = exposure_range.min.max(1) as u32;
        camera.max_lines = exposure_range.max.max(1) as u32;
        camera.line_step = exposure_range.step.max(1) as u32;
        eprintln!(
            "braun: {} stream {}x{} at {:.3} fps",
            camera.id,
            camera.width,
            camera.height,
            pixel_rate as f64 / hts as f64 / (u64::from(format.height) + vb as u64) as f64
        );
        Ok((Arc::new(camera), guard))
    }
}

impl Drop for ModeGuard {
    fn drop(&mut self) {
        let restore = || -> io::Result<()> {
            v4l2::set_subdev_format(
                &self.sensor,
                0,
                self.previous_format.width,
                self.previous_format.height,
                self.previous_format.code,
            )?;
            v4l2::set(&self.sensor, cid::VBLANK, self.vblank)?;
            v4l2::set(&self.sensor, cid::EXPOSURE, self.exposure)
        };
        if let Err(error) = restore() {
            eprintln!(
                "braun: {} restoring sensor mode failed: {error}",
                self.native.id
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readout_mode_uses_the_returned_colour_phase() {
        let config = StreamConfig {
            width: 9248,
            height: 6936,
            fps: 15,
        };
        let mut format = v4l2::MbusFormat {
            width: config.width,
            height: config.height,
            code: Bayer::Rggb.mbus_code(),
            ..Default::default()
        };
        assert!(matches!(mode_bayer(&format, config).unwrap(), Bayer::Rggb));
        format.code = Bayer::Bggr.mbus_code();
        assert!(matches!(mode_bayer(&format, config).unwrap(), Bayer::Bggr));
        format.code = 0;
        assert!(mode_bayer(&format, config).is_err());
        format.code = Bayer::Rggb.mbus_code();
        format.width /= 2;
        assert!(mode_bayer(&format, config).is_err());
    }

    #[test]
    fn main_high_speed_mode_rounds_up_to_an_even_frame_length() {
        let range = Range {
            min: 608,
            max: 1_047_278,
            step: 2,
        };
        assert_eq!(blanking(1296, 4032, 921_600_000, 60, range).unwrap(), 2514);
        assert_eq!(blanking(1296, 4032, 921_600_000, 30, range).unwrap(), 6324);
    }
    #[test]
    fn front_full_mode_reaches_sixty_and_full_main_mode_refuses_it() {
        let front = Range {
            min: 178,
            max: 63_071,
            step: 1,
        };
        assert_eq!(blanking(2464, 3768, 597_600_000, 60, front).unwrap(), 180);
        assert!(
            blanking(
                3468,
                7488,
                921_600_000,
                60,
                Range {
                    min: 634,
                    max: 1_045_106,
                    step: 2
                }
            )
            .is_err()
        );
    }
    #[test]
    fn invalid_and_out_of_range_timings_are_rejected() {
        let range = Range {
            min: 4,
            max: 100,
            step: 2,
        };
        assert!(blanking(100, 100, 600_000, 0, range).is_err());
        assert!(blanking(100, 100, 600_000, 241, range).is_err());
        assert!(blanking(100, 100, 600_000, 1, range).is_err());
        assert!(blanking(100, 0, 600_000, 60, range).is_err());
    }

    #[test]
    fn full_resolution_uses_fifteen_fps_and_refuses_thirty() {
        let range = Range {
            min: 682,
            max: 1_041_638,
            step: 2,
        };
        assert_eq!(
            blanking(6936, 10500, 1_200_000_000, 15, range).unwrap(),
            684
        );
        assert!(blanking(6936, 10500, 1_200_000_000, 30, range).is_err());
    }
}
