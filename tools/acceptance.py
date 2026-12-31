"""Report on the scenarios A01-A16 of the specification, docs/04-test-release.md, and T01-T16
of its addendum on temperature, ACCEPTANCE.md. T17 and T18 belong to later steps.

Reads the logs of finished checks and runs nothing itself:
    python3 -B tools/acceptance.py target/checks/offline.log target/checks/page.log
Writes acceptance.xml (JUnit) and acceptance.md next to the first log. A scenario fails when
one of its tests has failed, was not run or does not exist any more. Only names and results
get into the report, the messages of the tests stay in the logs.
"""

import hashlib
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

# "works" is what must go on, "refuses" what must be stopped or survived.
SCENARIOS = {
    "A01": ("empty directories, no internet", {
        "works": ["lab:map_is_empty_first_and_then_shows_only_real_hours",
                  "edge:empty_node_says_so_and_then_shows_the_release"],
        "refuses": ["ala:refused_release_changes_nothing",
                    "edge:import_is_refused_outside_of_the_stand"],
    }),
    "A02": ("blocks in any order, repeats, a lost answer", {
        "works": ["ala:blocks_are_received_in_any_order", "lab:blocks_reach_the_node_one_by_one",
                  "lab:published_release_replaces_the_shown_one_at_once"],
        "refuses": ["ala:refused_commit_keeps_the_active_release"],
    }),
    "A03": ("breaks of the link", {
        "works": ["lab:breaking_link_does_not_repeat_confirmed_blocks", "lab:outage_of_six_hours",
                  "lab:outage_of_two_days", "lab:outage_of_a_week",
                  "lab:nearly_received_release_is_finished_first"],
        "refuses": ["lab:refused_release_is_offered_once"],
    }),
    "A04": ("a stop and a loss of power at every step", {
        "works": ["lab:release_is_continued_after_a_restart_of_both_nodes"],
        "refuses": ["ala:stopped_process_leaves_a_whole_release",
                    "ala:killed_process_loses_no_confirmed_block",
                    "edge:import_killed_at_the_first_file", "edge:import_killed_in_the_middle",
                    "edge:import_killed_before_the_last_files",
                    "edge:import_killed_after_the_rename",
                    "edge:lost_power_leaves_a_whole_release"],
    }),
    "A05": ("wrong contents", {
        "works": ["ala:complete_release_is_verified"],
        "refuses": ["ala:wrong_block_is_refused_and_changes_nothing",
                    "ala:bad_object_is_dropped_whole",
                    "ala:only_one_exact_frame_is_accepted", "ala:structure_follows_the_schema",
                    "ala:sizes_are_limited_before_any_transfer",
                    "ala:a_node_takes_only_its_own_current_releases", "ala:numbers_only_grow",
                    "ala:refused_announcement_changes_nothing",
                    "lab:announced_release_keeps_its_number"],
    }),
    "A06": ("providers that do not answer", {
        "works": ["valley:limit_of_requests_stops_the_whole_provider",
                  "lab:calculated_release_reaches_the_map_and_stays_there_without_the_valley"],
        "refuses": ["valley:empty_answers_leave_nothing",
                    "valley:broken_answers_are_repeated_and_charged",
                    "valley:whole_object_instead_of_a_part_is_not_read",
                    "valley:nothing_is_asked_without_budget_or_time",
                    "valley:provider_that_does_not_help_is_left_alone",
                    "valley:every_required_value_of_every_main_hour_has_to_be_there",
                    "lab:only_whole_releases_with_new_numbers_and_fresh_inputs_are_issued"],
    }),
    "A07": ("a wrong clock and another certificate", {
        "works": ["ala:trust_returns_with_the_clock_or_after_a_restart",
                  "lab:journal_notes_restarts_and_changes_of_the_clock"],
        "refuses": ["edge:wrong_clock_hides_the_hours",
                    "ala:release_from_the_future_means_a_wrong_clock",
                    "lab:delivery_waits_for_the_time_of_the_node",
                    "lab:certificates_follow_the_time_of_the_stand",
                    "lab:valley_server_learns_that_its_certificate_is_refused"],
    }),
    "A08": ("the journal of observations", {
        "works": ["lab:observations_reach_the_valley_once", "ala:repeated_page_changes_nothing",
                  "ala:lost_events_and_a_new_journal_are_noted"],
        "refuses": ["ala:killed_process_loses_no_event",
                    "ala:cursor_of_another_journal_is_refused",
                    "ala:archive::tests::closed_cutoff_never_changes",
                    "lab:journal_survives_a_restart_and_its_damage_leaves_the_map"],
    }),
    "A09": ("foreign clients", {
        "works": ["lab:only_the_valley_server_reaches_the_private_listener"],
        "refuses": ["edge:client_is_known_by_its_exact_name",
                    "edge:only_reading_of_known_paths_is_allowed",
                    "lab:valley_server_gives_nothing_to_another_node"],
    }),
    "A10": ("a full, read-only or damaged disk", {
        "works": ["ala:only_own_leftovers_are_removed"],
        "refuses": ["edge:full_disk_keeps_the_active_release",
                    "edge:read_only_database_keeps_the_active_release",
                    "ala:damaged_active_release_gives_way_to_an_earlier_one",
                    "ala:foreign_or_lost_database_is_refused", "ala:loss_on_a_full_disk_is_noted",
                    "edge:damaged_and_foreign_releases_are_not_shown"],
    }),
    "A11": ("missing members, levels and measurements", {
        "works": ["ala:absent_fields_do_not_take_the_temperature_away",
                  "valley:map_agrees_with_points_and_is_accepted"],
        "refuses": ["ala:incomplete_ensemble_is_excluded",
                    "ala:chance_of_a_gust_needs_the_maximum_of_the_hour",
                    "valley:same_uuid_with_other_cells_is_another_grid",
                    "valley:field_of_another_grid_is_not_placed_on_the_old_nodes",
                    "valley:absent_level_is_named", "ala:t08_level_that_is_absent_is_not_replaced",
                    "edge:values_and_times_are_checked"],
    }),
    "A12": ("intervals, wind, layers of the air, the ground, midnight", {
        "works": ["ala:periods_of_the_plan_keep_their_water",
                  "ala:water_is_conserved_before_and_after_rounding",
                  "ala:mean_around_north_is_north",
                  "ala:wind_turns_through_north_and_calm_as_a_vector",
                  "ala:t09_profile_follows_an_inversion_and_free_limits_it",
                  "ala:hours_across_midnight_are_not_lost"],
        "refuses": ["ala:totals_of_different_starts_are_not_subtracted",
                    "ala:every_state_of_the_snow_line_is_reached",
                    "valley:cell_without_a_height_is_empty_and_not_counted",
                    "edge:only_hours_of_the_window_are_given"],
    }),
    "A13": ("the first and the last hour", {
        "works": ["ala:window_equals_the_reference_at_every_age",
                  "ala:states_change_exactly_at_their_boundaries",
                  "lab:map_is_empty_first_and_then_shows_only_real_hours"],
        "refuses": ["edge:time_ends_layers_but_not_the_description",
                    "ala:nothing_is_known_outside_the_schedule"],
    }),
    "A14": ("clients that hold an old release", {
        "works": ["lab:published_release_replaces_the_shown_one_at_once",
                  "edge:series_stays_whole_while_releases_change", "edge:page_works_in_a_browser"],
        "refuses": ["edge:versions_are_never_mixed", "ala:reader_never_mixes_releases",
                    "ala:held_release_is_whole_or_gone"],
    }),
    "A15": ("nothing comes from the future", {
        "works": ["valley:later_inputs_do_not_change_an_earlier_report",
                  "valley:number_of_threads_changes_nothing",
                  "ala:t02_only_what_was_ready_at_the_cutoff_is_used"],
        "refuses": ["valley:changed_journal_or_inputs_are_noticed",
                    "ala:late_arrivals_do_not_change_a_closed_snapshot",
                    "lab:published_release_does_not_depend_on_the_candidates"],
    }),
    "A16": ("no tokens and no outside networks", {
        "works": ["lab:two_isolated_processes_with_their_own_directories",
                  "lab:fixtures_are_read_on_a_clean_stand", "edge:page_works_in_a_browser"],
        "refuses": ["lab:probe_finds_a_broken_isolation", "edge:page_refers_to_nothing_outside",
                    "ala:lab_profile_replaces_every_address_and_secret"],
    }),
    "T01": ("temperature evaluation off, in shadow and with a wrong file", {
        "works": ["ala:temperature_evaluation_is_off_by_default",
                  "lab:published_release_does_not_depend_on_the_candidates"],
        "refuses": ["ala:evaluation_can_not_publish",
                    "lab:experiments_do_not_depend_on_each_other"],
    }),
    "T02": ("ready at the cutoff, a moment later, withdrawn", {
        "works": ["ala:t02_only_what_was_ready_at_the_cutoff_is_used",
                  "valley:t02_late_calculation_sees_only_its_cutoff_and_keeps_its_own_time"],
        "refuses": ["ala:t02_error_of_the_future_is_not_used",
                    "ala:t02_late_forecast_is_not_ahead_of_its_hour",
                    "ala:t15_withdrawn_measurement_does_not_return",
                    "valley:t02_late_candidate_and_withdrawn_measurement_are_not_compared"],
    }),
    "T03": ("numbers of the archive", {
        "works": ["ala:t03_first_day_is_the_published_one",
                  "ala:t03_second_day_is_the_published_one",
                  "ala:t03_third_day_is_the_published_one"],
    }),
    "T04": ("clock, restarts, repeated pages, two days without a link", {
        "works": ["ala:repeated_page_changes_nothing",
                  "ala:trust_returns_with_the_clock_or_after_a_restart",
                  "ala:return_to_an_earlier_state_changes_the_epoch", "lab:outage_of_two_days"],
        "refuses": ["ala:hour_uses_only_what_was_known_at_the_cutoff",
                    "ala:wrong_pages_and_an_unknown_time_are_refused",
                    "ala:cursor_of_another_journal_is_refused"],
    }),
    "T05": ("collision, plateau and the window of the label", {
        "works": ["ala:collision_marks_both_samples",
                  "ala:plateau_is_found_when_it_lasts_an_hour",
                  "ala:only_jumps_make_a_measurement_suspicious"],
        "refuses": ["ala:collision_leaves_the_hour_without_a_usable_label",
                    "ala:farther_than_a_quarter_of_an_hour_there_is_no_label"],
    }),
    "T06": ("another surface or product, another run", {
        "works": ["ala:another_surface_or_product_starts_a_new_series",
                  "valley:new_ground_starts_a_new_series_of_the_same_family"],
        "refuses": ["ala:series_are_never_joined",
                    "valley:learned_correction_needs_the_past_of_its_own_series"],
    }),
    "T07": ("hours between the supports and after the end", {
        "works": ["ala:t07_learned_model_stays_between_its_own_supports"],
        "refuses": ["ala:t07_stays_between_neighbours_of_one_run",
                    "ala:t07_finer_grid_of_ifs_is_not_prolonged"],
    }),
    "T08": ("way to the height with constant gradients", {
        "works": ["ala:t08_constant_gradients_go_up_and_down"],
        "refuses": ["ala:t08_nothing_is_carried_farther_than_1200_m",
                    "ala:t08_level_that_is_absent_is_not_replaced",
                    "ala:t08_every_absence_has_its_reason", "ala:broken_column_is_not_repaired"],
    }),
    "T09": ("way to the height with a profile", {
        "works": ["ala:t09_profile_follows_an_inversion_and_free_limits_it"],
        "refuses": ["ala:t09_only_pairs_from_150_to_1800_m_give_a_gradient"],
    }),
    "T10": ("composition of the mixes", {
        "works": ["ala:t10_mix_needs_all_of_its_members", "ala:t10_two_grids_of_ifs_are_one_voice",
                  "ala:t10_half_of_the_native_weight_is_enough",
                  "ala:t10_half_of_the_weight_is_enough"],
        "refuses": ["ala:t10_learned_model_does_not_touch_the_forecast",
                    "valley:t10_mix_without_one_member_disappears_alone"],
    }),
    "T11": ("the same release with and without the shadow", {
        "works": ["lab:published_release_does_not_depend_on_the_candidates"],
    }),
    "T12": ("leads, reserve and modes apart", {
        "works": ["ala:leads_of_different_kinds_and_the_reserve_stay_apart",
                  "valley:candidates_are_compared_with_the_forecast",
                  "ala:window_equals_the_reference_at_every_age"],
        "refuses": ["valley:simulated_archive_stays_apart",
                    "valley:later_inputs_do_not_change_an_earlier_report"],
    }),
    "T13": ("bounds of the learned corrections", {
        "works": ["ala:t13_median_may_be_of_any_sign_or_zero",
                  "ala:t13_medians_do_not_depend_on_each_other",
                  "ala:t13_short_correction_fades_and_ends"],
        "refuses": ["ala:t13_month_needs_240_hours_of_its_window",
                    "ala:t13_hour_of_the_day_needs_10_dates_of_its_own",
                    "ala:t13_two_errors_of_an_hour_are_one_or_a_conflict"],
    }),
    "T14": ("hours and spells of cold", {
        "works": ["ala:t14_missed_and_made_up_cold",
                  "ala:t14_missed_and_made_up_hours_are_the_published_ones",
                  "ala:t14_spells_of_the_archive_are_the_published_ones"],
        "refuses": ["ala:t14_lost_measurement_is_not_a_warm_hour"],
    }),
    "T15": ("other stations and a hidden hut", {
        "works": ["ala:t15_errors_of_the_stations_are_related",
                  "valley:t15_stations_are_compared_out_of_the_journal"],
        "refuses": ["ala:t15_nothing_new_is_known_until_the_queue_is_over",
                    "ala:t15_outage_does_not_reach_the_month",
                    "ala:t15_withheld_station_teaches_nothing",
                    "ala:t15_withheld_place_teaches_nothing"],
    }),
    "T16": ("decision about a candidate", {
        "works": ["ala:clear_gain_passes_only_after_30_days",
                  "ala:t16_later_hours_do_not_choose_the_control"],
        "refuses": ["ala:missed_cold_is_not_paid_for_by_the_mean",
                    "ala:dates_and_cold_spells_are_both_needed",
                    "ala:small_unsure_or_uneven_gain_is_refused",
                    "ala:t16_control_without_errors_stays"],
    }),
}
PASSED, FAILED, SKIPPED, ABSENT = "passed", "failed", "not run", "no such test"
RESULTS = {"ok": PASSED, "FAILED": FAILED, "ignored": SKIPPED}
RUNNING = re.compile(r"^ +Running (?:unittests )?(\S+) \((\S+)/deps/(\S+)-[0-9a-f]+\)")
TEST = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)")


def read(log, found, places):
    """Collects the results by crate, target and test, and where the programs were built."""
    # Cargo names the crate only before its unit tests. `make check-page` tests edge alone.
    crate, target = "edge", ""
    for line in log.read_text(errors="replace").splitlines():
        if running := RUNNING.match(line):
            target, place, binary = running.groups()
            places.append(Path(place))
            crate = binary if target.startswith("src/") else crate
        elif test := TEST.match(line):
            found.setdefault((crate, target, test[1]), []).append(RESULTS[test[2]])


def judge(found, wanted):
    """Result of a test that is named by its crate and the end of its path."""
    crate, name = wanted.split(":", 1)
    results = [some for (place, _, path), some in found.items()
               if place == crate and f"::{path}".endswith(f"::{name}")]
    # The same name in two places would hide that one of them is gone.
    if len(results) != 1:
        return "ambiguous name" if results else ABSENT
    if FAILED in results[0]:
        return FAILED
    # The page is opened by a check of its own, elsewhere its test is left out.
    return PASSED if PASSED in results[0] else SKIPPED


def digest(paths):
    whole = hashlib.sha256()
    for path in sorted(paths):
        whole.update(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path}\n".encode())
    return whole.hexdigest()


def build(place):
    """What was tested: the version, the sources, the programs and the configuration."""
    def said(*command):
        return subprocess.run(command, capture_output=True, text=True, check=True).stdout.strip()

    sources = [path for top in ("crates", "contracts") for path in Path(top).rglob("*")
               if path.is_file()]
    facts = {"version": said(str(place / "valley"), "--version"),
             "compiler": said("rustc", "--version"),
             "sources sha256": digest([*sources, Path("Cargo.toml"), Path("Cargo.lock")])}
    for name in ("valley", "edge", "lab"):
        facts[f"{name} sha256"] = hashlib.sha256((place / name).read_bytes()).hexdigest()
    for path in sorted(Path("config").glob("*.yaml")):
        facts[f"{path} sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
    return facts


def main():
    logs = [Path(name) for name in sys.argv[1:]]
    if not logs:
        sys.exit(__doc__)
    out = logs[0].parent
    reports = [out / "acceptance.xml", out / "acceptance.md"]
    for report in reports:
        report.unlink(missing_ok=True)
    found, places = {}, []
    for log in logs:
        read(log, found, places)
    if not places:
        sys.exit(f"no tests in {logs[0]}")
    facts = build(places[0])

    root = ET.Element("testsuites", name="A01-A16, T01-T16")
    lines = ["# A01-A16, T01-T16", "", *(f"- {name}: `{value}`" for name, value in facts.items()), "",
             "| Scenario | Kind | Test | Result |", "|---|---|---|---|"]
    bad = []
    for scenario, (title, kinds) in SCENARIOS.items():
        suite = ET.SubElement(root, "testsuite", name=f"{scenario} {title}")
        properties = ET.SubElement(suite, "properties")
        for name, value in facts.items():
            ET.SubElement(properties, "property", name=name, value=value)
        results = [(kind, name, judge(found, name)) for kind, names in kinds.items()
                   for name in names]
        for kind, name, result in results:
            case = ET.SubElement(suite, "testcase", classname=f"{scenario}.{kind}", name=name)
            if result != PASSED:
                where = ", ".join(map(str, logs))
                ET.SubElement(case, "failure", message=f"{result}, see {where}")
                bad.append(f"{scenario} {name}: {result}")
            lines.append(f"| {scenario} {title} | {kind} | `{name}` | {result} |")
        failures = sum(result != PASSED for _, _, result in results)
        suite.attrib.update(tests=str(len(results)), failures=str(failures))
    tests = sum(int(suite.get("tests")) for suite in root)
    root.attrib.update(tests=str(tests), failures=str(len(bad)))
    ET.indent(root)
    ET.ElementTree(root).write(reports[0], encoding="utf-8", xml_declaration=True)
    reports[1].write_text("\n".join(lines) + "\n")
    whole = len(SCENARIOS) - len({line.split()[0] for line in bad})
    print(*bad, f"{whole} of {len(SCENARIOS)} scenarios passed, {tests} checks", sep="\n")
    sys.exit(bool(bad))


main()
