use std::collections::{BTreeMap, HashMap, HashSet};

use crate::models::{ActiveCall, GroupedEvent, GroupedResponder, status_order};
use crate::scraper::parse_time_received;

type DedupeKey<'a> = (String, &'a str, &'a str, &'a str, &'a str);
type ResponderKey<'a> = (&'a str, &'a str, &'a str);

/// Groups flat active call rows by `external_id`, deduplicating exact rows.
///
/// Preserves first-seen order of events and rows within each event.
pub fn group_by_external_id(calls: &[ActiveCall]) -> BTreeMap<String, Vec<&ActiveCall>> {
    let mut grouped: BTreeMap<String, Vec<&ActiveCall>> = BTreeMap::new();
    let mut seen: HashSet<DedupeKey<'_>> = HashSet::new();

    for call in calls {
        let external_id = call.external_id();
        let key: DedupeKey<'_> = (
            external_id.clone(),
            call.unit.as_str(),
            call.agency.as_str(),
            call.dispatch_area.as_str(),
            call.status.as_str(),
        );
        if seen.insert(key) {
            grouped.entry(external_id).or_default().push(call);
        }
    }

    grouped
}

/// Parses flat active call rows into grouped events keyed by `external_id`.
///
/// For each event, responders are grouped by `(unit, agency, dispatch_area)` with
/// unique statuses sorted by ascending `status_order`.
pub fn parse_active_calls(calls: &[ActiveCall]) -> BTreeMap<String, GroupedEvent> {
    let by_event = group_by_external_id(calls);
    let mut result = BTreeMap::new();

    for (external_id, event_calls) in by_event {
        let Some(first_call) = event_calls.first() else {
            continue;
        };

        let mut responder_indices: HashMap<ResponderKey<'_>, usize> = HashMap::new();
        let mut responders: Vec<GroupedResponder> = Vec::new();
        let mut seen_statuses: Vec<HashSet<&str>> = Vec::new();

        for call in &event_calls {
            let key: ResponderKey<'_> = (
                call.unit.as_str(),
                call.agency.as_str(),
                call.dispatch_area.as_str(),
            );

            let idx = *responder_indices.entry(key).or_insert_with(|| {
                let next = responders.len();
                responders.push(GroupedResponder {
                    unit: call.unit.clone(),
                    agency: call.agency.clone(),
                    dispatch_area: call.dispatch_area.clone(),
                    statuses: Vec::new(),
                });
                seen_statuses.push(HashSet::new());
                next
            });

            if seen_statuses[idx].insert(call.status.as_str()) {
                responders[idx].statuses.push(call.status.clone());
            }
        }

        for responder in &mut responders {
            responder
                .statuses
                .sort_by_key(|status| status_order(status));
        }

        let parsed_time = parse_time_received(&first_call.time_received);

        result.insert(
            external_id.clone(),
            GroupedEvent {
                external_id,
                time_received: first_call.time_received.clone(),
                parsed_time,
                call_type: first_call.call_type.clone(),
                location: first_call.location.clone(),
                responders,
            },
        );
    }

    result
}
