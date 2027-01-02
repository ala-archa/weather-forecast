//! Fields that a service of the provider has already cut to our area. They become the same
//! records as the whole ones: the same source, grid, nodes and surface. Only the parser and
//! the address tell where they have come from.

use std::sync::Arc;

use url::Url;

use ala::domain::{Geometry, UtcInstant, UtcSecond};
use ala::geo::LonLat;
use ala::ingest::Excerpt;
use ala::store::Purpose;

use super::super::Statistic;
use super::super::grib::{Area, Field, read_message, split_messages};
use super::super::index::Period;
use super::super::product::{Product, Variable, Window};
use super::{
    Cut, DECODING, Failure, FieldError, LoadError, Loader, Report, Run, Wish, check_nodes, judged,
    lock,
};
use crate::download::{Ask, DownloadError};

/// A lead with the profile has 30 kB.
const WINDOW_MAX_BYTES: u64 = 256 * 1024;
/// A lead with the profile has 64 messages.
const MESSAGES_MAX: usize = 200;
/// The service keeps the runs for some days more and refuses a question about an older one
/// like an unwelcome guest.
const KEPT_S: i64 = 5 * 24 * 3600;
/// Of a page that comes instead of the fields, for the log.
const PAGE_CHARS: usize = 120;
/// What the service says about a file that it does not have.
const ABSENT: &str = "data file is not present";

/// The fields of one answer, its address and the time when it came.
type Answered = (Vec<Cut>, UtcInstant);

impl Loader {
    /// Version of the code that makes the records of this loader.
    pub(super) fn parser(&self) -> &'static str {
        match &self.product.window {
            Some(window) if self.is_window => window.parser,
            _ => self.product.parser,
        }
    }

    pub(super) fn check_age(&self, start: UtcSecond) -> Result<(), LoadError> {
        let now = self.now()?.second().unix();
        if now - start.unix() > KEPT_S {
            let reason = "the service is not asked about a run that is so old";
            return Err(LoadError::NoWindow(reason.to_owned()));
        }
        Ok(())
    }

    /// Takes the surface that is known already when it differs from this one only by the
    /// rounding: a window is packed anew, and every other geometry starts a new series.
    pub(super) fn familiar(&self, new: Geometry, error: f64) -> Result<Geometry, LoadError> {
        if self.product.window.is_none() {
            return Ok(new);
        }
        let keeper = lock(&self.keeper);
        for parser in self.product.parsers() {
            let last = keeper
                .catalog
                .last_geometry(&self.source, self.product.grid, parser)?;
            let is_same = |last: &Geometry| {
                last.place() == new.place()
                    && last.nodes().iter().zip(new.nodes()).all(|(one, other)| {
                        let heights = one.surface_m.zip(other.surface_m);
                        heights.is_some_and(|(one, other)| (one - other).abs() <= error)
                    })
            };
            if let Some(last) = last.filter(is_same) {
                return Ok(last);
            }
        }
        Ok(new)
    }

    /// The surface with its address and the times when it was seen and received.
    pub(super) async fn window_surface(
        &self,
        start: UtcSecond,
        wish: &Wish,
    ) -> Result<(Cut, String, (UtcInstant, UtcInstant)), LoadError> {
        let answered = self.window(start, 0, std::slice::from_ref(wish)).await;
        let (cuts, at) = answered
            .map_err(|error| match error {
                FieldError::Stop(error) => error,
                other => LoadError::NoWindow(other.to_string()),
            })?
            .ok_or(LoadError::Unpublished)?;
        let cut = cuts.into_iter().next();
        let cut = cut.ok_or_else(|| LoadError::NoWindow("no surface".to_owned()))?;
        let uri = self.window_url(start, 0, &[wish.variable]).to_string();
        Ok((cut, uri, (at, at)))
    }

    /// Loads and keeps the fields of one lead, all of them or none.
    pub(super) async fn window_file(
        self: &Arc<Self>,
        run: &Run,
        lead_h: u32,
        wishes: &[Wish],
        report: &mut Report,
    ) -> Result<(), LoadError> {
        let taken = match self.window(run.start, lead_h, wishes).await {
            Ok(Some((cuts, at))) => {
                let taken = wishes.iter().zip(cuts).map(|(wish, cut)| {
                    check_nodes(&cut, run)?;
                    let uri = self.window_url(run.start, lead_h, &[wish.variable]);
                    let what = (wish, cut.period);
                    self.describe(run, what, uri.to_string(), (at, at), &cut.excerpt, None)
                });
                taken.collect::<Result<Vec<_>, _>>()
            }
            Ok(None) => {
                report.set_unpublished(None, lead_h);
                return Ok(());
            }
            Err(error) => Err(error),
        };
        match taken {
            Ok(taken) => {
                (report.new, report.rejected) = self.keep(taken).await?;
                Ok(())
            }
            Err(FieldError::Stop(error)) => Err(error),
            Err(error) => {
                // The whole files of this lead may be better.
                report.is_broken = true;
                report.failures.push(Failure {
                    lead_h,
                    field: "window".to_owned(),
                    reason: error.to_string(),
                });
                Ok(())
            }
        }
    }

    /// Asks for all these fields at once. Nothing when the file is not published.
    async fn window(
        &self,
        start: UtcSecond,
        lead_h: u32,
        wishes: &[Wish],
    ) -> Result<Option<Answered>, FieldError> {
        let variables: Vec<&'static Variable> = wishes.iter().map(|one| one.variable).collect();
        let url = self.window_url(start, lead_h, &variables);
        let ask = Ask {
            url: url.clone(),
            part: None,
            version: None,
            limit: WINDOW_MAX_BYTES,
            purpose: Purpose::Data,
        };
        let answer = match self.get(&ask).await {
            Ok(answer) => answer,
            Err(failed) if matches!(failed.error, DownloadError::Missing) => return Ok(None),
            Err(failed) => {
                return Err(match judged(&url, failed) {
                    // All leads are at the same service, and its attempts take minutes.
                    FieldError::Broken(url, failed) => FieldError::Stop(LoadError::Download {
                        url,
                        source: Box::new(failed),
                    }),
                    other => other,
                });
            }
        };
        let received_at = self.now()?;
        let (product, area) = (self.product, self.area);
        let wanted: Vec<_> = wishes
            .iter()
            .map(|one| (one.variable, one.periods.clone()))
            .collect();
        // Nobody closes the semaphore.
        let _place = DECODING.acquire().await;
        let cuts = tokio::task::spawn_blocking(move || {
            read_window((product, area), &answer.body, (start, lead_h), &wanted)
        });
        let cuts = cuts.await.map_err(LoadError::from)??;
        Ok(cuts.map(|cuts| (cuts, received_at)))
    }

    /// With the address of a single field anybody can ask for it again.
    fn window_url(&self, run: UtcSecond, lead_h: u32, variables: &[&Variable]) -> Url {
        let mut url = self.route.base.clone();
        url.set_query(Some(
            &self.product.window_query(self.area, variables, run, lead_h),
        ));
        url
    }
}

/// Finds the wanted fields in an answer, in their order. Whatever is wrong with one of the
/// messages, none of them is used. Nothing when the service does not have the file.
pub(super) fn read_window(
    (product, area): (&Product, Area),
    body: &[u8],
    (run, lead_h): (UtcSecond, u32),
    wanted: &[(&Variable, Vec<Period>)],
) -> Result<Option<Vec<Cut>>, FieldError> {
    let no_window = || FieldError::Damaged("the product has no windows".to_owned());
    let window = product.window.as_ref().ok_or_else(no_window)?;
    if !body.starts_with(b"GRIB") {
        let page = String::from_utf8_lossy(body);
        if page.to_ascii_lowercase().contains(ABSENT) {
            return Ok(None);
        }
        let reason = format!("a page comes instead of the fields: {}", words(&page));
        return Err(FieldError::Damaged(reason));
    }
    let nodes = product.window_nodes(area).ok_or_else(no_window)?;
    let messages = split_messages(body)?;
    if messages.len() > MESSAGES_MAX {
        return Err(FieldError::Unlike(format!("{} messages", messages.len())));
    }
    let mut fields = Vec::new();
    for message in messages {
        let mut found = read_message(message)?;
        let (Some(field), true) = (found.pop(), found.is_empty()) else {
            return Err(FieldError::Unlike("not a single field".to_owned()));
        };
        check_window(&field, &nodes, run, lead_h)?;
        fields.push(field);
    }
    let cuts = wanted.iter().map(|(variable, periods)| {
        let mut found = periods.iter().filter_map(|period| {
            let is_it = |field: &&Field| {
                let one = std::slice::from_ref(period);
                let checked = product.check_apart_from_nodes(variable, None, field, run, one);
                checked.is_ok()
            };
            let mut same = fields.iter().filter(is_it);
            same.next().map(|first| (*period, first, same))
        });
        let (period, field, repeats) = found
            .next()
            .ok_or_else(|| FieldError::Unlike(format!("{variable} is absent")))?;
        let values = values(field, nodes.len());
        // The sums of the first hours are written twice.
        for other in repeats {
            if self::values(other, nodes.len()) != values {
                let reason = format!("{variable} comes twice and differs");
                return Err(FieldError::Damaged(reason));
            }
        }
        if let Some(reason) = variable.rejection(&values, field.packing_error) {
            return Err(FieldError::Damaged(format!("{variable}: {reason}")));
        }
        let error = packing_error(window, field, &values);
        Ok(Cut {
            nodes: nodes.clone(),
            excerpt: Excerpt::new(error, values)?,
            rejection: None,
            period,
        })
    });
    cuts.collect::<Result<Vec<_>, _>>().map(Some)
}

/// What every message of an answer has to have, also one that came only because of its
/// name or its level.
fn check_window(
    field: &Field,
    nodes: &[(u32, LonLat)],
    run: UtcSecond,
    lead_h: u32,
) -> Result<(), FieldError> {
    let end = run.checked_add(i64::from(lead_h) * 3600);
    let end = end.map_err(LoadError::from)?;
    let has_nodes = (0..=nodes.len())
        .map(|index| field.grid.location(index))
        .eq(nodes.iter().map(|(_, place)| Some(*place)).chain([None]));
    for (is_same, what) in [
        (field.run == run, "run"),
        (field.end == end, "end"),
        (has_nodes, "window"),
    ] {
        if !is_same {
            return Err(FieldError::Unlike(format!("a message has another {what}")));
        }
    }
    Ok(())
}

fn values(field: &Field, count: usize) -> Vec<Option<f32>> {
    (0..count).map(|index| field.value(index)).collect()
}

/// That of the whole field. A window with one value says nothing about the steps, but a
/// sum that has lost half a step may still seem to decrease.
fn packing_error(window: &Window, field: &Field, values: &[Option<f32>]) -> f64 {
    let is_constant = values.windows(2).all(|pair| pair[0] == pair[1]);
    if field.statistic == Statistic::Sum && is_constant {
        field.packing_error.max(window.constant_sum_error)
    } else {
        field.packing_error
    }
}

/// The beginning of a page without its tags and without anything that a terminal obeys.
fn words(page: &str) -> String {
    let mut is_tag = false;
    let text: String = page
        .chars()
        .filter(|one| {
            let is_inside = is_tag || *one == '<';
            is_tag = is_inside && *one != '>';
            !is_inside
        })
        .map(|one| if one.is_ascii_graphic() { one } else { ' ' })
        .collect();
    let text: Vec<&str> = text.split_whitespace().collect();
    text.join(" ").chars().take(PAGE_CHARS).collect()
}
