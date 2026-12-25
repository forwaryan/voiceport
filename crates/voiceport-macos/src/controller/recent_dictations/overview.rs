//! Aggregate only saved GUI dictations, independently of the visible page and filters.
use super::{Controller, Entry};
use objc2::AnyThread;
use objc2_foundation::{
    NSCalendar, NSCalendarIdentifierGregorian, NSCalendarOptions, NSCalendarUnit, NSDate,
    NSTimeZone,
};
use serde::Serialize;
use std::io;
use unicode_segmentation::UnicodeSegmentation;

const DAYS: usize = 140;
const TYPING_SPEED: u64 = 40;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Overview {
    pub entries: usize,
    pub missing_text: usize,
    pub characters: u64,
    pub recording_samples: usize,
    pub recording_ms: Option<u64>,
    pub speed_per_minute: Option<f64>,
    pub typing_per_minute: u64,
    pub saved_ms: Option<u64>,
    pub today_characters: u64,
    pub last_30_days_characters: u64,
    pub last_30_days_entries: usize,
    pub recognition_samples: usize,
    pub mean_recognition_ms: Option<f64>,
    pub days: Vec<Day>,
    pub storage_warning: bool,
    #[serde(skip)]
    end: f64,
    pub timed_characters: u64,
    #[serde(skip)]
    recognition_ms: u128,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Day {
    pub date: String,
    pub characters: u64,
    pub missing_text: usize,
    #[serde(skip)]
    pub weekday: usize,
    #[serde(skip)]
    start: f64,
}

impl Controller {
    pub(crate) fn history_overview(&self) -> io::Result<Overview> {
        let store = self
            .recent_dictations
            .store
            .as_ref()
            .ok_or(io::ErrorKind::NotFound)?;
        let calendar = NSCalendar::initWithCalendarIdentifier(NSCalendar::alloc(), unsafe {
            NSCalendarIdentifierGregorian
        })
        .ok_or(io::ErrorKind::InvalidData)?;
        calendar.setTimeZone(&NSTimeZone::localTimeZone());
        let mut summary = Overview::new(&calendar, &NSDate::date())?;
        summary.storage_warning = self.history_storage_warning().is_some() || store.has_legacy();
        store.visit_saved(|entry, body| summary.include(entry, body))?;
        Ok(summary.finish())
    }
}

impl Overview {
    pub(super) fn new(calendar: &NSCalendar, now: &NSDate) -> io::Result<Self> {
        let mut days = Vec::with_capacity(DAYS);
        for offset in (0..DAYS).rev() {
            let date = calendar
                .dateByAddingUnit_value_toDate_options(
                    NSCalendarUnit::Day,
                    -(offset as isize),
                    now,
                    NSCalendarOptions::empty(),
                )
                .ok_or(io::ErrorKind::InvalidData)?;
            let parts = calendar.components_fromDate(
                NSCalendarUnit::Year
                    | NSCalendarUnit::Month
                    | NSCalendarUnit::Day
                    | NSCalendarUnit::Weekday,
                &date,
            );
            days.push(Day {
                date: format!(
                    "{:04}-{:02}-{:02}",
                    parts.year(),
                    parts.month(),
                    parts.day()
                ),
                weekday: (parts.weekday() as usize + 5) % 7,
                start: calendar.startOfDayForDate(&date).timeIntervalSince1970(),
                characters: 0,
                missing_text: 0,
            });
        }
        Ok(Self {
            entries: 0,
            missing_text: 0,
            characters: 0,
            recording_samples: 0,
            recording_ms: None,
            speed_per_minute: None,
            typing_per_minute: TYPING_SPEED,
            saved_ms: None,
            today_characters: 0,
            last_30_days_characters: 0,
            last_30_days_entries: 0,
            recognition_samples: 0,
            mean_recognition_ms: None,
            days,
            storage_warning: false,
            end: calendar
                .dateByAddingUnit_value_toDate_options(
                    NSCalendarUnit::Day,
                    1,
                    now,
                    NSCalendarOptions::empty(),
                )
                .map(|day| calendar.startOfDayForDate(&day).timeIntervalSince1970())
                .ok_or(io::ErrorKind::InvalidData)?,
            timed_characters: 0,
            recognition_ms: 0,
        })
    }

    pub(super) fn include(&mut self, entry: &Entry, body: Option<&str>) {
        self.entries += 1;
        let count = body.map(|text| {
            text.graphemes(true)
                .filter(|g| !g.chars().all(char::is_whitespace))
                .count() as u64
        });
        if let Some(count) = count {
            self.characters += count;
            if let Some(ms) = entry.recording_ms.filter(|&ms| ms > 0) {
                self.recording_samples += 1;
                self.timed_characters += count;
                let total = self.recording_ms.get_or_insert(0);
                *total = total.saturating_add(ms);
            }
        } else {
            self.missing_text += 1;
        }
        let time = entry.metadata.created_at_unix_ms as f64 / 1000.;
        let index = self.days.partition_point(|day| day.start <= time);
        if index == 0 || time >= self.end {
            return;
        }
        let day = &mut self.days[index - 1];
        day.characters += count.unwrap_or_default();
        day.missing_text += usize::from(count.is_none());
        if index > DAYS - 30 {
            self.last_30_days_entries += 1;
            self.last_30_days_characters += count.unwrap_or_default();
            if let Some(ms) = entry.recognition_ms {
                self.recognition_samples += 1;
                self.recognition_ms += u128::from(ms);
            }
        }
    }

    pub(super) fn finish(mut self) -> Self {
        self.today_characters = self.days[DAYS - 1].characters;
        if let Some(ms) = self.recording_ms {
            self.speed_per_minute = Some(self.timed_characters as f64 * 60_000. / ms as f64);
            self.saved_ms =
                Some((self.timed_characters * (60_000 / TYPING_SPEED)).saturating_sub(ms));
        }
        if self.recognition_samples > 0 {
            self.mean_recognition_ms =
                Some(self.recognition_ms as f64 / self.recognition_samples as f64);
        }
        self
    }
}
