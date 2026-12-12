# energybrain-han

A pure parser (and encoder) for the HAN frames of a Kaifa smart meter, as a Tibber Pulse
forwards them raw over MQTT. It does no I/O and has no dependencies beyond core and `jiff`;
the HDLC CRC-16 is written by hand.

## The meter

The meter is a Kaifa **MA304H3E**: 3-phase, list id `KFM_001`, on an IT net (so UL2 reads
0). The Pulse publishes one complete HDLC frame (`7e … 7e`) per MQTT message:

| List | Elements (1-phase / 3-phase) | Sent | Content |
|---|---|---|---|
| 1 | 1 / 1 | every ~2.5 s | active import power (W) |
| 2 | 9 / 13 | every 10 s | list id, meter id, meter type, P+, P−, Q+, Q− (W/var), currents (mA), voltages (0.1 V) |
| 3 | 14 / 18 | hourly at hh:00:10 | list 2 + meter clock, cumulative A+, A−, R+, R− (Wh/varh) |

The element count tells the lists apart. The Pulse also publishes its own JSON status on
the same topic; `parse` returns `HanError::NotHdlc` for it, and the MQTT adapter ignores it.

`parse` returns every value in the lists: power and reactive power, `Phases::One`/`Three`
currents and voltages, and the four registers (`Kvar`, `Kvarh`, `Ampere`, `Volt` are core
units). energybrain uses only import power (`MeterPower`) and the A+ register
(`MeterCumulative`).

## Time

- **Frame date-times are local wall-clock time.** The 12-byte COSEM date-time has its UTC
  deviation unspecified (`0x8000`), so `MeterTime::to_timestamp` resolves it in the
  configured zone. In the repeated fall-back hour, the clock-status DST bit (`0x80`) picks
  the summer or the winter instant.
- **The list-3 registers are captured at the hour shift** (Norwegian HAN specification),
  but the meter's clock reads hh:00:10 when it sends them. `Register::captured_at` moves a
  clock within the first minute of an hour back to hh:00:00, so the hour's energy is
  `Measured` at the boundary rather than interpolated across a 10 s delay.

## Encoding

`encode` is the exact inverse of `parse`: it reproduces the real fixtures byte for byte. The
simulator uses it to play the meter. The HDLC framing (`hdlc.rs`) and the DLMS
data-notification (`dlms.rs`) are shared by both directions.

## Fixtures

`tests/fixtures/han/kaifa_ma304h3e_list{1,2,3}.hex` (at the repository root) are real frames
with the meter serial replaced by `1234567890123456` and the frame checksum recomputed.
**Never commit a real meter serial.**
