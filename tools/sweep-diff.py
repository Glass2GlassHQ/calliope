import json, sys

if len(sys.argv) != 3:
    raise SystemExit('usage: sweep-diff.py <previous run dir> <current run dir>')
previous_run, current_run = sys.argv[1:3]
REPORTS = ('fate-suite', 'fate-suite-seek', 'gst-medias', 'gst-medias-seek')


def revisions(run):
    return dict(line.split() for line in open(f'{run}/revisions'))


def entries_by_scenario(run, report):
    return {entry['report']['scenario']: entry for entry in json.load(open(f'{run}/{report}.json'))}


before, after = revisions(previous_run), revisions(current_run)
print(f"g2g {before['g2g']} -> {after['g2g']}, calliope {before['calliope']} -> {after['calliope']}")
for report in REPORTS:
    previous_entries = entries_by_scenario(previous_run, report)
    for scenario, entry in sorted(entries_by_scenario(current_run, report).items()):
        previous_class = previous_entries[scenario]['class'] if scenario in previous_entries else 'new'
        if entry['class'].startswith('g2g-') and entry['class'] != previous_class:
            print(f"{previous_class} -> {entry['class']}  {scenario}  {entry['note'][:160]}")
