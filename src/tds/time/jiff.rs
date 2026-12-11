//! Mappings between TDS and [jiff] types (with the `jiff` feature flag
//! enabled). jiff is the recommended date and time library.
//!
//! | jiff | Sent as | Read from |
//! |---|---|---|
//! | [`civil::Date`] | `date` | `date` |
//! | [`civil::Time`] | `time` | `time` |
//! | [`civil::DateTime`] | `datetime2` | `datetime2`, `datetime`, `smalldatetime` |
//! | [`Timestamp`] | `datetime2`, in UTC | `datetimeoffset`; `datetime2`, taken as UTC |
//! | [`ZonedDateTime`] | `datetimeoffset` | `datetimeoffset` |
//!
//! These are the mappings of the deprecated `chrono` module, type for type,
//! so moving from chrono changes nothing on the wire. Without the `tds73`
//! feature, only [`civil::DateTime`] maps, to and from `datetime`.
//!
//! - **Precision:** `time`, `datetime2` and `datetimeoffset` hold 100 ns, so
//!   finer nanoseconds are cut, not rounded. `datetime` holds 1/300 s and is
//!   rounded to the nearest tick, as the server rounds a literal.
//! - **Range:** SQL Server holds years 1 to 9999 (`datetime`: 1753 to 9999).
//!   A value outside that is an error when it is sent, not when it is built.
//! - **Time zones:** a `datetimeoffset` stores an offset in whole minutes, not
//!   a time zone. A [`ZonedDateTime`] is sent with its offset at that instant,
//!   and one read back has a fixed-offset [`tz::TimeZone`].
//! - **The last hours of 9999:** jiff's [`Timestamp::MAX`] is
//!   9999-12-30T22:00:00.999999999Z, short of SQL Server's last instant, so a
//!   value later than that in UTC is an error to read as a [`Timestamp`] or a
//!   [`ZonedDateTime`]. A `datetime2` there still reads as a
//!   [`civil::DateTime`].
//!
//! [jiff]: https://docs.rs/jiff

use crate::tds::codec::ColumnData;
use jiff::civil::{Date, DateTime, Time};
#[cfg(feature = "tds73")]
use jiff::tz::{Offset, TimeZone};
use jiff::SignedDuration;
pub use jiff::{civil, tz, Timestamp, ZonedDateTime};

const SECONDS_PER_DAY: i64 = 86_400;

fn cannot_interpret(data: &ColumnData<'_>, ty: &str) -> crate::Error {
    crate::Error::Conversion(format!("cannot interpret {data:?} as a {ty} value").into())
}

/// `days` comes from untrusted server bytes: one past what `Date` holds is
/// clamped instead of failing.
fn from_days(days: i64, start_year: i16) -> Date {
    days.checked_mul(SECONDS_PER_DAY)
        .and_then(|secs| {
            Date::constant(start_year, 1, 1)
                .checked_add(SignedDuration::from_secs(secs))
                .ok()
        })
        .unwrap_or(if days < 0 { Date::MIN } else { Date::MAX })
}

fn to_days(date: Date, start_year: i16) -> i64 {
    date.duration_since(Date::constant(start_year, 1, 1))
        .as_secs()
        / SECONDS_PER_DAY
}

fn from_millis(ms: u32) -> crate::Result<Time> {
    let err = || crate::Error::Conversion(format!("{ms} ms is past midnight").into());
    let hour = i8::try_from(ms / 3_600_000).map_err(|_| err())?;
    let (minute, second) = ((ms / 60_000 % 60) as i8, (ms / 1000 % 60) as i8);

    Time::new(hour, minute, second, (ms % 1000 * 1_000_000) as i32).map_err(|_| err())
}

fn from_datetime(dt: super::DateTime) -> crate::Result<DateTime> {
    let time = from_millis(dt.millis_of_day()?)?;
    Ok(from_days(dt.days().into(), 1900).to_datetime(time))
}

#[cfg(feature = "tds73")]
fn from_smalldatetime(dt: super::SmallDateTime) -> crate::Result<DateTime> {
    let time = from_millis(dt.minutes_of_day()? * 60_000)?;
    Ok(from_days(dt.days().into(), 1900).to_datetime(time))
}

/// `increments` and `scale` come from untrusted server bytes: `scale > 9`
/// would underflow `9 - scale` and a large `increments` overflow, so both
/// saturate, and a time of day past 24 hours wraps, as in the other modules.
#[cfg(feature = "tds73")]
fn from_increments(increments: u64, scale: u8) -> Time {
    let pow = 9u32.saturating_sub(u32::from(scale));
    let ns = increments.saturating_mul(10u64.saturating_pow(pow));

    Time::MIN.wrapping_add(SignedDuration::from_nanos(
        i64::try_from(ns).unwrap_or(i64::MAX),
    ))
}

#[cfg(feature = "tds73")]
fn from_datetime2(dt2: super::DateTime2) -> DateTime {
    from_days(dt2.date.days().into(), 1)
        .to_datetime(from_increments(dt2.time.increments, dt2.time.scale))
}

/// The instant a `datetime2` names in UTC, which is what the `datetime2` part
/// of a `datetimeoffset` holds.
#[cfg(feature = "tds73")]
fn from_utc(dt2: super::DateTime2) -> crate::Result<Timestamp> {
    let utc = from_datetime2(dt2);

    Offset::UTC.to_timestamp(utc).map_err(|_| {
        crate::Error::Conversion(
            format!(
                "{utc}Z is later than jiff's Timestamp::MAX, {}",
                Timestamp::MAX
            )
            .into(),
        )
    })
}

#[cfg(feature = "tds73")]
fn from_datetimeoffset(dto: super::DateTimeOffset) -> crate::Result<ZonedDateTime> {
    let timestamp = from_utc(dto.datetime2)?;

    // A malformed server offset that `Offset` cannot hold falls back to UTC,
    // as in the other modules.
    let offset = Offset::from_seconds(i32::from(dto.offset) * 60).unwrap_or(Offset::UTC);

    Ok(timestamp.to_zoned_datetime(TimeZone::fixed(offset)))
}

/// 10^-7 s since midnight: nanoseconds past the last 100 are cut.
#[cfg(feature = "tds73")]
fn to_time(time: Time) -> super::Time {
    let ns = time.duration_since(Time::MIN).as_nanos();

    super::Time {
        increments: (ns / 100) as u64,
        scale: 7,
    }
}

/// A day before year 1 becomes one the encoder rejects.
#[cfg(feature = "tds73")]
fn to_datetime2(dt: DateTime) -> super::DateTime2 {
    super::DateTime2::new(
        super::Date::from_signed_days(to_days(dt.date(), 1)),
        to_time(dt.time()),
    )
}

#[cfg(feature = "tds73")]
fn to_utc(timestamp: Timestamp) -> super::DateTime2 {
    to_datetime2(Offset::UTC.to_datetime(timestamp))
}

/// `datetimeoffset` stores whole minutes: an offset with seconds becomes
/// `DateTimeOffset::OFFSET_WITH_SECONDS`, which the encoder rejects, instead
/// of being cut.
#[cfg(feature = "tds73")]
fn to_datetimeoffset(zoned: &ZonedDateTime) -> super::DateTimeOffset {
    let secs = zoned.offset().seconds();
    let offset = match secs % 60 {
        // Within ±25:59:59, so i16 holds the minutes.
        0 => (secs / 60) as i16,
        _ => super::DateTimeOffset::OFFSET_WITH_SECONDS,
    };

    super::DateTimeOffset::new(to_utc(zoned.timestamp()), offset)
}

/// `datetime`: days since 1900-01-01 and 1/300 s ticks since midnight,
/// rounded to the nearest tick as the server rounds a literal (00:00:00.999
/// is 00:00:01.000). The last tick of a day rounds up into the next day.
#[cfg(not(feature = "tds73"))]
fn to_datetime(dt: DateTime) -> super::DateTime {
    let mut days = to_days(dt.date(), 1900) as i32;
    let ns = dt.time().duration_since(Time::MIN).as_nanos() as u64;
    let mut ticks = ((ns * 3 + 5_000_000) / 10_000_000) as u32;

    if ticks == 300 * 86_400 {
        days += 1;
        ticks = 0;
    }

    super::DateTime::new(days, ticks)
}

impl<'a> crate::FromSql<'a> for DateTime {
    fn from_sql(data: &'a ColumnData<'static>) -> crate::Result<Option<Self>> {
        match data {
            ColumnData::DateTime(dt) => dt.map(from_datetime).transpose(),
            #[cfg(feature = "tds73")]
            ColumnData::SmallDateTime(dt) => dt.map(from_smalldatetime).transpose(),
            #[cfg(feature = "tds73")]
            ColumnData::DateTime2(dt2) => Ok(dt2.map(from_datetime2)),
            _ => Err(cannot_interpret(data, "civil::DateTime")),
        }
    }
}

impl crate::FromSqlOwned for DateTime {
    fn from_sql_owned(data: ColumnData<'static>) -> crate::Result<Option<Self>> {
        <Self as crate::FromSql>::from_sql(&data)
    }
}

#[cfg(feature = "tds73")]
from_sql!(
    Time:
        ColumnData::Time(ref time) => time.map(|time| from_increments(time.increments, time.scale));
    Date:
        ColumnData::Date(ref date) => date.map(|date| from_days(date.days().into(), 1))
);

#[cfg(feature = "tds73")]
impl<'a> crate::FromSql<'a> for Timestamp {
    fn from_sql(data: &'a ColumnData<'static>) -> crate::Result<Option<Self>> {
        match data {
            ColumnData::DateTimeOffset(dto) => dto.map(|dto| from_utc(dto.datetime2)).transpose(),
            ColumnData::DateTime2(dt2) => dt2.map(from_utc).transpose(),
            _ => Err(cannot_interpret(data, "Timestamp")),
        }
    }
}

#[cfg(feature = "tds73")]
impl crate::FromSqlOwned for Timestamp {
    fn from_sql_owned(data: ColumnData<'static>) -> crate::Result<Option<Self>> {
        <Self as crate::FromSql>::from_sql(&data)
    }
}

#[cfg(feature = "tds73")]
impl<'a> crate::FromSql<'a> for ZonedDateTime {
    fn from_sql(data: &'a ColumnData<'static>) -> crate::Result<Option<Self>> {
        match data {
            ColumnData::DateTimeOffset(dto) => dto.map(from_datetimeoffset).transpose(),
            _ => Err(cannot_interpret(data, "ZonedDateTime")),
        }
    }
}

#[cfg(feature = "tds73")]
impl crate::FromSqlOwned for ZonedDateTime {
    fn from_sql_owned(data: ColumnData<'static>) -> crate::Result<Option<Self>> {
        <Self as crate::FromSql>::from_sql(&data)
    }
}

#[cfg(feature = "tds73")]
to_sql!(self_,
        Date: (ColumnData::Date, super::Date::from_signed_days(to_days(*self_, 1)));
        Time: (ColumnData::Time, to_time(*self_));
        DateTime: (ColumnData::DateTime2, to_datetime2(*self_));
        Timestamp: (ColumnData::DateTime2, to_utc(*self_));
        ZonedDateTime: (ColumnData::DateTimeOffset, to_datetimeoffset(self_));
);

#[cfg(feature = "tds73")]
into_sql!(self_,
        Date: (ColumnData::Date, super::Date::from_signed_days(to_days(self_, 1)));
        Time: (ColumnData::Time, to_time(self_));
        DateTime: (ColumnData::DateTime2, to_datetime2(self_));
        Timestamp: (ColumnData::DateTime2, to_utc(self_));
        ZonedDateTime: (ColumnData::DateTimeOffset, to_datetimeoffset(&self_));
);

#[cfg(not(feature = "tds73"))]
to_sql!(self_,
        DateTime: (ColumnData::DateTime, to_datetime(*self_));
);

#[cfg(not(feature = "tds73"))]
into_sql!(self_,
        DateTime: (ColumnData::DateTime, to_datetime(self_));
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FromSql, FromSqlOwned, IntoSql, ToSql};
    use jiff::civil::{date, time};

    fn encode(data: ColumnData<'_>) -> crate::Result<()> {
        use crate::tds::codec::Encode;

        let mut buf = bytes::BytesMut::new();
        data.encode(&mut crate::BytesMutWithTypeInfo::new(&mut buf))
    }

    fn assert_conversion_error<T: std::fmt::Debug>(res: crate::Result<T>, what: &str) {
        assert!(
            matches!(res, Err(crate::Error::Conversion(_))),
            "{what}: {res:?}"
        );
    }

    #[test]
    fn day_counts_match_the_server_epochs() {
        // The ends of `date` and `datetime`, as `Date` and `DateTime` count
        // them on the wire.
        assert_eq!(to_days(date(1, 1, 1), 1), 0);
        assert_eq!(to_days(date(9999, 12, 31), 1), 3_652_058);
        assert_eq!(to_days(date(1753, 1, 1), 1900), -53_690);
        assert_eq!(to_days(date(9999, 12, 31), 1900), 2_958_463);

        assert_eq!(from_days(3_652_058, 1), date(9999, 12, 31));
        assert_eq!(from_days(-53_690, 1900), date(1753, 1, 1));
    }

    #[test]
    fn from_days_clamps_on_overflow() {
        assert_eq!(from_days(200_000_000, 1), Date::MAX);
        assert_eq!(from_days(-200_000_000, 1), Date::MIN);
        assert_eq!(from_days(i64::MAX, 1), Date::MAX);
        assert_eq!(from_days(i64::MIN, 1), Date::MIN);
    }

    #[test]
    fn datetime_rounds_to_the_millisecond() {
        let get = |ticks| {
            let cd = ColumnData::DateTime(Some(crate::tds::time::DateTime::new(0, ticks)));
            DateTime::from_sql(&cd).unwrap().unwrap().time()
        };

        assert_eq!(get(300), time(0, 0, 1, 0));
        assert_eq!(get(299), time(0, 0, 0, 997_000_000));
        assert_eq!(get(2), time(0, 0, 0, 7_000_000));
        assert_eq!(get(25_919_999), time(23, 59, 59, 997_000_000));
    }

    #[test]
    fn out_of_range_times_are_conversion_errors() {
        use crate::tds::time::{DateTime as Tds, SmallDateTime};

        let dt = ColumnData::DateTime(Some(Tds::new(0, 300 * 86_400)));
        assert_conversion_error(DateTime::from_sql(&dt), "24:00 datetime");
        assert_conversion_error(DateTime::from_sql_owned(dt), "24:00 datetime, owned");

        let sdt = ColumnData::SmallDateTime(Some(SmallDateTime::new(0, 1440)));
        assert!(DateTime::from_sql(&sdt).is_err());
    }

    #[test]
    fn other_types_are_conversion_errors() {
        let int = ColumnData::I32(Some(1));
        assert_conversion_error(DateTime::from_sql(&int), "int as civil::DateTime");

        #[cfg(feature = "tds73")]
        {
            assert_conversion_error(Date::from_sql(&int), "int as Date");
            assert_conversion_error(Time::from_sql(&int), "int as Time");
            assert_conversion_error(Timestamp::from_sql(&int), "int as Timestamp");
            assert_conversion_error(ZonedDateTime::from_sql(&int), "int as ZonedDateTime");

            // A datetime2 has no offset to put in a ZonedDateTime.
            let dt2 = date(2020, 4, 20).at(16, 20, 0, 0).into_sql();
            assert_conversion_error(ZonedDateTime::from_sql(&dt2), "datetime2 as ZonedDateTime");
        }
    }

    #[cfg(not(feature = "tds73"))]
    #[test]
    fn to_datetime_rounds_to_the_nearest_tick_and_carries_the_day() {
        let ticks = |h, m, s, nano| {
            let dt = to_datetime(date(1900, 1, 1).at(h, m, s, nano));
            (dt.days(), dt.seconds_fragments())
        };

        // 299.7 ticks rounds up to the next second; 299.49 stays.
        assert_eq!(ticks(0, 0, 0, 999_000_000), (0, 300));
        assert_eq!(ticks(0, 0, 0, 998_300_000), (0, 299));
        assert_eq!(ticks(0, 0, 0, 998_500_000), (0, 300));
        assert_eq!(ticks(23, 59, 59, 999_000_000), (1, 0));
        assert_eq!(ticks(23, 59, 59, 998_000_000), (0, 25_919_999));
    }

    #[cfg(not(feature = "tds73"))]
    #[test]
    fn civil_datetime_round_trip_legacy() {
        let dt = date(1990, 1, 1).at(12, 0, 0, 0);
        let cd: ColumnData<'static> = dt.into_sql();

        assert!(matches!(cd, ColumnData::DateTime(Some(_))));
        assert_eq!(DateTime::from_sql(&cd).unwrap(), Some(dt));
        assert_eq!(dt.to_sql(), cd);
    }

    #[cfg(not(feature = "tds73"))]
    #[test]
    fn datetimes_outside_1753_to_9999_are_encode_errors() {
        // The last rounds up to 10000-01-01.
        for dt in [
            date(1, 1, 1).at(0, 0, 0, 0),
            date(1752, 12, 31).at(23, 59, 59, 0),
            date(9999, 12, 31).at(23, 59, 59, 999_000_000),
        ] {
            assert_conversion_error(encode(dt.to_sql()), &dt.to_string());
            assert_conversion_error(encode(dt.into_sql()), &dt.to_string());
        }

        encode(date(1753, 1, 1).at(0, 0, 0, 0).to_sql()).unwrap();
        encode(date(9999, 12, 31).at(23, 59, 59, 997_000_000).to_sql()).unwrap();
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn smalldatetime_converts() {
        let cd = ColumnData::SmallDateTime(Some(crate::tds::time::SmallDateTime::new(1, 1439)));
        assert_eq!(
            DateTime::from_sql(&cd).unwrap(),
            Some(date(1900, 1, 2).at(23, 59, 0, 0))
        );
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn datetime_from_legacy_datetime_column() {
        let cd = ColumnData::DateTime(Some(crate::tds::time::DateTime::new(0, 0)));
        assert_eq!(
            DateTime::from_sql(&cd).unwrap(),
            Some(date(1900, 1, 1).at(0, 0, 0, 0))
        );
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn round_trips() {
        let d = date(2021, 6, 15);
        let cd: ColumnData<'static> = d.into_sql();
        assert!(matches!(cd, ColumnData::Date(Some(_))));
        assert_eq!(Date::from_sql(&cd).unwrap(), Some(d));
        assert_eq!(d.to_sql(), cd);

        let t = time(13, 37, 42, 123_456_700);
        let cd: ColumnData<'static> = t.into_sql();
        assert!(matches!(cd, ColumnData::Time(Some(_))));
        assert_eq!(Time::from_sql(&cd).unwrap(), Some(t));
        assert_eq!(t.to_sql(), cd);

        let dt = date(2000, 12, 31).at(23, 59, 58, 100);
        let cd: ColumnData<'static> = dt.into_sql();
        assert!(matches!(cd, ColumnData::DateTime2(Some(_))));
        assert_eq!(DateTime::from_sql(&cd).unwrap(), Some(dt));
        assert_eq!(dt.to_sql(), cd);

        let ts = Offset::UTC
            .to_timestamp(date(2015, 3, 4).at(1, 2, 3, 0))
            .unwrap();
        let cd: ColumnData<'static> = ts.into_sql();
        assert!(matches!(cd, ColumnData::DateTime2(Some(_))));
        assert_eq!(Timestamp::from_sql(&cd).unwrap(), Some(ts));
        assert_eq!(ts.to_sql(), cd);

        let zoned = ts.to_zoned_datetime(TimeZone::fixed(Offset::constant(3)));
        let cd: ColumnData<'static> = zoned.clone().into_sql();
        assert!(matches!(cd, ColumnData::DateTimeOffset(Some(_))));
        // `ZonedDateTime` equality compares instants only: check the offset too.
        let read = ZonedDateTime::from_sql(&cd).unwrap().unwrap();
        assert_eq!((read.timestamp(), read.offset()), (ts, Offset::constant(3)));
        let read = ZonedDateTime::from_sql_owned(cd.clone()).unwrap().unwrap();
        assert_eq!((read.timestamp(), read.offset()), (ts, Offset::constant(3)));
        assert_eq!(zoned.to_sql(), cd);
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn a_datetimeoffset_reads_as_its_instant_and_offset() {
        let local = date(2015, 3, 4).at(1, 2, 3, 0);
        let offset = Offset::from_seconds(-(5 * 3600 + 30 * 60)).unwrap();
        let zoned = offset
            .to_timestamp(local)
            .unwrap()
            .to_zoned_datetime(TimeZone::fixed(offset));
        let cd: ColumnData<'static> = zoned.clone().into_sql();

        // On the wire: UTC, and the offset in minutes.
        match &cd {
            ColumnData::DateTimeOffset(Some(dto)) => {
                assert_eq!(dto.offset, -330);
                assert_eq!(
                    from_datetime2(dto.datetime2),
                    date(2015, 3, 4).at(6, 32, 3, 0)
                );
            }
            other => panic!("{other:?}"),
        }

        let read = ZonedDateTime::from_sql(&cd).unwrap().unwrap();
        assert_eq!(read.datetime(), local);
        assert_eq!(read.time_zone().to_fixed_offset().unwrap(), offset);
        assert_eq!(Timestamp::from_sql(&cd).unwrap(), Some(zoned.timestamp()));
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn a_datetime2_reads_as_a_utc_timestamp() {
        let utc = date(2020, 2, 27).at(19, 10, 0, 0);
        let cd = utc.into_sql();
        assert_eq!(
            Timestamp::from_sql(&cd).unwrap(),
            Some(Offset::UTC.to_timestamp(utc).unwrap())
        );
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn nanoseconds_past_the_last_100_are_cut() {
        assert_eq!(to_time(time(0, 0, 0, 199)).increments, 1);
        assert_eq!(
            to_time(time(23, 59, 59, 999_999_999)).increments,
            863_999_999_999
        );

        let dt = date(2020, 1, 1).at(0, 0, 0, 999_999_999);
        assert_eq!(
            DateTime::from_sql(&dt.into_sql()).unwrap(),
            Some(date(2020, 1, 1).at(0, 0, 0, 999_999_900))
        );
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn malformed_server_values_do_not_panic() {
        use crate::tds::time::{Date as TdsDate, DateTime2, DateTimeOffset, Time as TdsTime};

        // Scale past 9, increments past a day, a date past 9999 and an
        // offset past what `Offset` holds.
        let time = ColumnData::Time(Some(TdsTime::new(u64::MAX, 200)));
        Time::from_sql(&time).unwrap();

        let past_9999 = DateTime2::new(TdsDate::new(0xFF_FFFF), TdsTime::new(0, 7));
        assert_eq!(
            DateTime::from_sql(&ColumnData::DateTime2(Some(past_9999))).unwrap(),
            Some(DateTime::from_parts(Date::MAX, Time::MIN))
        );

        let in_2020 = DateTime2::new(TdsDate::new(737_424), TdsTime::new(0, 7));
        let dto = ColumnData::DateTimeOffset(Some(DateTimeOffset::new(in_2020, i16::MAX)));
        let read = ZonedDateTime::from_sql(&dto).unwrap().unwrap();
        assert_eq!(read.offset(), Offset::UTC);
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn dates_before_year_1_are_encode_errors() {
        let plus_one = Offset::constant(1);

        // Not `Date::MIN`: at noon UTC it is before `Timestamp::MIN`.
        for d in [date(0, 12, 31), date(-5, 1, 1), date(-9998, 1, 1)] {
            let dt = d.at(12, 0, 0, 0);
            let ts = Offset::UTC.to_timestamp(dt).unwrap();
            let zoned = ts.to_zoned_datetime(TimeZone::fixed(plus_one));

            for data in [
                d.to_sql(),
                dt.to_sql(),
                ts.to_sql(),
                zoned.to_sql(),
                d.into_sql(),
                dt.into_sql(),
                ts.into_sql(),
                zoned.clone().into_sql(),
            ] {
                assert_conversion_error(encode(data), &d.to_string());
            }
        }

        // Year 1 locally, year 0 in UTC, which is what datetimeoffset stores.
        let zoned = plus_one
            .to_timestamp(date(1, 1, 1).at(0, 30, 0, 0))
            .unwrap()
            .to_zoned_datetime(TimeZone::fixed(plus_one));
        assert_conversion_error(encode(zoned.to_sql()), "0001-01-01T00:30+01:00");
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn year_1_and_9999_encode() {
        for d in [date(1, 1, 1), date(9999, 12, 31)] {
            let dt = d.at(23, 59, 59, 999_999_900);
            encode(d.to_sql()).unwrap();
            encode(dt.to_sql()).unwrap();
        }

        let first = Offset::UTC
            .to_timestamp(date(1, 1, 1).at(0, 0, 0, 0))
            .unwrap();
        for ts in [first, Timestamp::MAX] {
            encode(ts.to_sql()).unwrap();
            encode(ts.to_zoned_datetime(TimeZone::UTC).to_sql()).unwrap();
        }
    }

    /// `Timestamp::MAX` keeps room for any offset, so it stops 26 hours short
    /// of the server's last instant.
    #[cfg(feature = "tds73")]
    #[test]
    fn utc_values_past_jiffs_timestamp_max_are_conversion_errors() {
        use crate::tds::time::DateTimeOffset;

        let max = Timestamp::MAX;
        let read = Timestamp::from_sql(&max.into_sql()).unwrap().unwrap();
        assert_eq!(read, Timestamp::new(max.as_second(), 999_999_900).unwrap());

        let last_day = date(9999, 12, 31).at(0, 0, 0, 0);
        let dt2 = to_datetime2(last_day);
        let dto = ColumnData::DateTimeOffset(Some(DateTimeOffset::new(dt2, 0)));

        assert_conversion_error(
            Timestamp::from_sql(&ColumnData::DateTime2(Some(dt2))),
            "datetime2 as Timestamp",
        );
        assert_conversion_error(Timestamp::from_sql(&dto), "datetimeoffset as Timestamp");
        assert_conversion_error(
            ZonedDateTime::from_sql(&dto),
            "datetimeoffset as ZonedDateTime",
        );

        // As a civil value it reads.
        assert_eq!(
            DateTime::from_sql(&ColumnData::DateTime2(Some(dt2))).unwrap(),
            Some(last_day)
        );
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn offsets_the_server_cannot_store_are_encode_errors() {
        let local = date(2024, 5, 6).at(1, 2, 3, 0);
        let zoned = |secs| {
            let offset = Offset::from_seconds(secs).unwrap();
            offset
                .to_timestamp(local)
                .unwrap()
                .to_zoned_datetime(TimeZone::fixed(offset))
        };

        // Seconds, and past ±14:00.
        for secs in [
            30,
            -30,
            3600 + 1,
            15 * 3600,
            -15 * 3600,
            25 * 3600 + 59 * 60,
        ] {
            let z = zoned(secs);
            assert_conversion_error(encode(z.to_sql()), &format!("{secs} s"));
            assert_conversion_error(encode(z.into_sql()), &format!("{secs} s"));
        }

        for secs in [-14 * 3600, -90 * 60, 0, 14 * 3600] {
            encode(zoned(secs).to_sql()).unwrap();
        }
    }

    #[cfg(feature = "tds73")]
    #[test]
    fn null_maps_to_none() {
        assert_eq!(Date::from_sql(&ColumnData::Date(None)).unwrap(), None);
        assert_eq!(Time::from_sql(&ColumnData::Time(None)).unwrap(), None);
        assert_eq!(
            DateTime::from_sql(&ColumnData::DateTime2(None)).unwrap(),
            None
        );
        assert_eq!(
            Timestamp::from_sql(&ColumnData::DateTime2(None)).unwrap(),
            None
        );
        assert_eq!(
            ZonedDateTime::from_sql(&ColumnData::DateTimeOffset(None)).unwrap(),
            None
        );

        assert_eq!(
            Option::<ZonedDateTime>::None.to_sql(),
            ColumnData::DateTimeOffset(None)
        );
        assert_eq!(
            Option::<Timestamp>::None.into_sql(),
            ColumnData::DateTime2(None)
        );
    }
}
