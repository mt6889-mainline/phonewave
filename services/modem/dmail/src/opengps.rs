//! OpenGPS stream client for Location1 and GeoClue's NMEA readers.
//! The receiver service owns the hardware and starts on demand.

use std::collections::BTreeSet;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_channel::Receiver;
use async_executor::LocalExecutor;
use async_io::{Async, Timer};
use futures_lite::{
    future,
    io::{AsyncReadExt, AsyncWriteExt},
};

use crate::bus::{self, Bus, Command, Fix, LocationProps, Satellite};
use crate::location::Report;
use crate::nmea;

const SIZE: usize = 108;
const DUAL_SIZE: usize = SIZE + 64;

async fn read_packet(
    stream: &mut Async<UnixStream>,
    packet: &mut [u8; DUAL_SIZE],
) -> std::io::Result<usize> {
    stream.read_exact(&mut packet[..SIZE]).await?;
    if &packet[..4] == b"OGP2" {
        stream.read_exact(&mut packet[SIZE..]).await?;
        Ok(DUAL_SIZE)
    } else {
        Ok(SIZE)
    }
}

async fn connect(socket: &Path) -> std::io::Result<Async<UnixStream>> {
    let mut stream = Async::<UnixStream>::connect(socket).await?;
    // Request both signal tables. Older receivers ignore this and send OGP1.
    stream.write_all(&[2]).await?;
    Ok(stream)
}

pub fn serve(
    ex: &LocalExecutor<'static>,
    socket: PathBuf,
    bus: &Bus,
    feed: &nmea::Feed,
    commands: Receiver<Command>,
) -> Receiver<Command> {
    eprintln!("dmail: OpenGPS socket {}", socket.display());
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
                        task =
                            Some(spawner.spawn(receive(socket.clone(), bus.clone(), feed.clone())));
                    }
                }
            })
            .await;
    })
    .detach();
    rest
}

async fn receive(socket: PathBuf, bus: Bus, feed: nmea::Feed) {
    let mut delay = 2;
    loop {
        bus.update_chip_location(|p| *p = LocationProps::with_state("searching"));
        if let Ok(mut stream) = connect(&socket).await {
            let mut packet = [0u8; DUAL_SIZE];
            loop {
                let size = future::race(
                    async { read_packet(&mut stream, &mut packet).await.ok() },
                    async {
                        Timer::after(Duration::from_secs(12)).await;
                        None
                    },
                )
                .await;
                let Some((props, report)) = size.and_then(|n| decode(&packet[..n], bus::now()))
                else {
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

// One entry per signal, one count per space vehicle. The optional second
// table follows the same PRN ordering and never increases the geometry count.
fn decode(packet: &[u8], now: i64) -> Option<(LocationProps, Option<Report>)> {
    match packet.len() {
        SIZE if &packet[..4] == b"OGP1" => (),
        DUAL_SIZE if &packet[..4] == b"OGP2" => (),
        _ => return None,
    }
    let time = i64::from_le_bytes(packet[4..12].try_into().ok()?);
    let mut props = LocationProps::with_state("searching");
    let mut tracked = 0u32;
    let mut used = 0u32;
    for (signals, (band, frequency)) in packet[44..]
        .chunks_exact(64)
        .zip([("L1 C/A", 1575420000.0), ("L5", 1176450000.0)])
    {
        for (i, pair) in signals.chunks_exact(2).enumerate() {
            let flags = pair[1];
            if !matches!(flags, 0 | 1 | 5 | 7) || (flags == 0 && pair[0] != 0) {
                return None;
            }
            if flags == 0 {
                continue;
            }
            tracked |= 1 << i;
            if flags & 2 != 0 {
                used |= 1 << i;
            }
            props.satellites.push(Satellite {
                system: "gps",
                number: (i + 1) as u16,
                band,
                frequency: Some(frequency),
                cn0: Some(f64::from(pair[0])),
                elevation: None,
                azimuth: None,
                tracked: true,
                used: flags & 2 != 0,
                ephemeris: flags & 4 != 0,
                almanac: false,
            });
        }
    }
    props.satellites_tracked = tracked.count_ones();
    props.satellites_used = used.count_ones();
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
    fn connects_to_the_configured_receiver_when_it_appears() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("test.sock");
        assert!(future::block_on(connect(&socket)).is_err());
        let listener = UnixListener::bind(&socket).unwrap();
        let mut client = future::block_on(connect(&socket)).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let mut request = [0];
        server.read_exact(&mut request).unwrap();
        assert_eq!(request, [2]);
        server.write_all(&sample()).unwrap();
        let mut packet = [0; DUAL_SIZE];
        let size = future::block_on(read_packet(&mut client, &mut packet)).unwrap();
        assert_eq!(&packet[..size], &sample());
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
    fn counts_satellites_once_across_signals() {
        let mut p = [0; DUAL_SIZE];
        p[..SIZE].copy_from_slice(&sample());
        assert!(decode(&p, 12345).is_none());
        p[..4].copy_from_slice(b"OGP2");
        assert!(decode(&p[..SIZE], 12345).is_none());
        p[SIZE..SIZE + 2].copy_from_slice(&[37, 5]);
        p[SIZE + 10..SIZE + 12].copy_from_slice(&[32, 1]);
        let (props, report) = decode(&p, 12345).unwrap();
        assert_eq!(props.satellites_tracked, 6);
        assert_eq!(props.satellites_used, 4);
        assert_eq!(report.unwrap().used, 4);
        assert_eq!(props.satellites.len(), 7);
        let signal = &props.satellites[5];
        assert_eq!(
            (signal.band, signal.number, signal.frequency),
            ("L5", 1, Some(1176450000.))
        );
        assert!(signal.tracked && !signal.used);
        p[SIZE + 1] = 7;
        p[51] = 1;
        assert!(decode(&p, 12345).is_none());
        p[SIZE + 1] = 2;
        assert!(decode(&p, 12345).is_none());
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
