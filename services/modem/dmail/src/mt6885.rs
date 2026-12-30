//! On-demand MT6885 L1 receiver. The helper owns GPSDL. dmail handles each
//! D-Bus subscriber and GeoClue's NMEA readers just as for the modem.

use std::collections::BTreeSet;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use async_channel::Receiver;
use async_executor::LocalExecutor;
use async_io::{Async, Timer};
use futures_lite::{future, io::AsyncReadExt};

use crate::bus::{self, Bus, Command, Fix, LocationProps, Satellite};
use crate::location::Report;
use crate::nmea;

const SOCKET: &str = "/run/opengps-mt6885/location.sock";
const SIZE: usize = 108;

pub fn available() -> bool {
    Path::new("/dev/gpsdl0").exists()
        && Path::new(SOCKET)
            .metadata()
            .is_ok_and(|m| m.file_type().is_socket())
}

pub fn serve(
    ex: &LocalExecutor<'static>,
    bus: &Bus,
    feed: &nmea::Feed,
    commands: Receiver<Command>,
) -> Receiver<Command> {
    bus.take_location();
    let (forward, rest) = async_channel::unbounded();
    let (bus, feed) = (bus.clone(), feed.clone());
    ex.spawn(async move {
        let spawner = LocalExecutor::new();
        spawner
            .run(async {
                let mut names = BTreeSet::new();
                let mut task = None;
                while let Ok(command) = commands.recv().await {
                    match command {
                        Command::LocationStart(name, reply) => {
                            names.insert(name);
                            let _ = reply.try_send(Ok(()));
                        }
                        Command::LocationStop(name, reply) => {
                            names.remove(&name);
                            let _ = reply.try_send(Ok(()));
                        }
                        Command::NameLost(name) => {
                            names.remove(&name);
                        }
                        other => {
                            if forward.send(other).await.is_err() {
                                break;
                            }
                            continue;
                        }
                    }
                    if names.is_empty() {
                        // Dropping the task cancels the read and closes the socket.
                        drop(task.take());
                        bus.update_chip_location(|p| *p = LocationProps::with_state("off"));
                    } else if task.is_none() {
                        task = Some(spawner.spawn(receive(bus.clone(), feed.clone())));
                    }
                }
            })
            .await;
    })
    .detach();
    rest
}

async fn receive(bus: Bus, feed: nmea::Feed) {
    let mut delay = 2;
    loop {
        bus.update_chip_location(|p| *p = LocationProps::with_state("searching"));
        if let Ok(mut stream) = Async::<UnixStream>::connect(SOCKET).await {
            loop {
                let mut packet = [0u8; SIZE];
                let received = future::race(
                    async { stream.read_exact(&mut packet).await.is_ok() },
                    async {
                        Timer::after(Duration::from_secs(12)).await;
                        false
                    },
                )
                .await;
                if !received {
                    break;
                }
                let Some((props, report)) = decode(&packet, bus::now()) else {
                    break;
                };
                delay = 2;
                bus.update_chip_location(|p| *p = props);
                if let Some(report) = report {
                    feed.send(&report);
                }
            }
        }
        bus.update_chip_location(|p| *p = LocationProps::with_state("unavailable"));
        Timer::after(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(60);
    }
}

// Version 1, little endian. A zero timestamp is a search report. The 32
// pairs are GPS PRNs 1..32 in order, with C/N0 and tracked/used/orbit bits.
fn decode(packet: &[u8; SIZE], now: i64) -> Option<(LocationProps, Option<Report>)> {
    if &packet[..4] != b"OGP1" {
        return None;
    }
    let time = i64::from_le_bytes(packet[4..12].try_into().ok()?);
    let mut props = LocationProps::with_state("searching");
    for (i, pair) in packet[44..].chunks_exact(2).enumerate() {
        let flags = pair[1];
        if flags & !7 != 0 || (flags & 2 != 0 && flags != 7) {
            return None;
        }
        if flags & 1 == 0 {
            continue;
        }
        props.satellites_tracked += 1;
        props.satellites_used += u32::from(flags & 2 != 0);
        props.satellites.push(Satellite {
            system: "gps",
            number: (i + 1) as u16,
            band: "L1 C/A",
            frequency: Some(1575420000.0),
            cn0: Some(f64::from(pair[0])),
            elevation: None,
            azimuth: None,
            tracked: true,
            used: flags & 2 != 0,
            ephemeris: flags & 4 != 0,
            almanac: false,
        });
    }
    if time == 0 && props.satellites_used == 0 {
        return Some((props, None));
    }
    let value = |i: usize| f64::from_le_bytes(packet[i..i + 8].try_into().unwrap());
    let (latitude, longitude, altitude, hdop) = (value(12), value(20), value(28), value(36));
    if props.satellites_used < 4
        || time <= 0
        || now.abs_diff(time / 1000) > 10
        || !(-90.0..=90.0).contains(&latitude)
        || !(-180.0..=180.0).contains(&longitude)
        || !(-500.0..=10000.0).contains(&altitude)
        || !(hdop > 0. && hdop <= 10.)
    {
        return None;
    }
    props.state = "fixed".into();
    props.fix = Some(Fix {
        latitude,
        longitude,
        altitude: Some(altitude),
        time,
        // HDOP is dimensionless, not an estimate in metres.
        accuracy: f64::NAN,
        ..Fix::default()
    });
    let report = Report {
        latitude: Some(latitude),
        longitude: Some(longitude),
        time_ms: Some(time as u64),
        altitude: Some(altitude as f32),
        hdop: Some(hdop as f32),
        used: props.satellites_used,
        ..Report::default()
    };
    Some((props, Some(report)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> [u8; SIZE] {
        let mut p = [0; SIZE];
        p[..4].copy_from_slice(b"OGP1");
        p[4..12].copy_from_slice(&12345000_i64.to_le_bytes());
        for (field, value) in p[12..44]
            .chunks_exact_mut(8)
            .zip([51.4_f64, -0.01, 10.0, 1.5])
        {
            field.copy_from_slice(&value.to_le_bytes());
        }
        for sat in p[44..52].chunks_exact_mut(2) {
            sat.copy_from_slice(&[35, 7]);
        }
        p[106..].copy_from_slice(&[30, 1]);
        p
    }
    #[test]
    fn publishes_gps_tracks_and_an_nmea_fix() {
        let (props, report) = decode(&sample(), 12345).unwrap();
        assert_eq!(props.state, "fixed");
        assert_eq!(props.satellites_tracked, 5);
        assert_eq!(props.satellites_used, 4);
        assert_eq!(props.satellites.last().unwrap().number, 32);
        assert!(props.fix.unwrap().accuracy.is_nan());
        assert!(
            nmea::sentences(&report.unwrap())
                .unwrap()
                .contains(",1,04,1.5,")
        );
    }
    #[test]
    fn no_position_during_acquisition() {
        let mut p = [0; SIZE];
        p[..4].copy_from_slice(b"OGP1");
        p[44..46].copy_from_slice(&[21, 1]);
        let (props, report) = decode(&p, 12345).unwrap();
        assert!(props.fix.is_none() && report.is_none());
        assert_eq!(props.state, "searching");
        assert_eq!(props.satellites_tracked, 1);
    }
    #[test]
    fn rejects_invalid_or_stale_positions() {
        let mut p = sample();
        assert!(decode(&p, 12400).is_none());
        p[45] = 1;
        assert!(decode(&p, 12345).is_none());
        p[45] = 7;
        p[12..20].copy_from_slice(&f64::NAN.to_le_bytes());
        assert!(decode(&p, 12345).is_none());
    }
}
