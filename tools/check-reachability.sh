#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  tools/check-reachability.sh --staged
  tools/check-reachability.sh --working-tree
  tools/check-reachability.sh --range <base> <head>

Fail when the GPUI client crate carries a library module its binary cannot
reach.

A `pub mod` in crates/scribe-client/src/lib.rs compiles, passes its unit tests
and is never flagged as dead code, whether or not `scribe-client` ever uses
it. This walks the binary's import closure (main.rs, its submodules, and every
library module those reach) and reports the modules outside it.

A module that is deliberately not wired yet is listed in
tools/reachability-baseline.txt as `unwired-module <name>`. The check fails
when an unwired module is missing from that file, and also when a listed
module has become reachable, so the list can only shrink.

Inbound protocol messages and layout actions are not checked here: their
dispatchers in main.rs have no wildcard arm, so rustc already refuses a
variant nobody has decided about.
EOF
}

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "error: must run inside a git work tree" >&2
    exit 2
fi

if [[ $# -eq 0 ]]; then
    usage >&2
    exit 2
fi

mode=""
base_ref=""
head_ref=""
temp_dir=""
rows_file=""
found_file=""
expected_file=""
unexpected_file=""
stale_file=""

cleanup() {
    if [[ -n "$temp_dir" && -d "$temp_dir" ]]; then
        rm -rf "$temp_dir"
    fi
    rm -f "$rows_file" "$found_file" "$expected_file" "$unexpected_file" "$stale_file"
}
trap cleanup EXIT

case "$1" in
    --staged)
        if [[ $# -ne 1 ]]; then
            usage >&2
            exit 2
        fi
        mode="staged"
        ;;
    --working-tree)
        if [[ $# -ne 1 ]]; then
            usage >&2
            exit 2
        fi
        mode="working-tree"
        ;;
    --range)
        if [[ $# -ne 3 ]]; then
            usage >&2
            exit 2
        fi
        mode="range"
        base_ref="$2"
        head_ref="$3"
        ;;
    --help | -h)
        usage
        exit 0
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac

repo_root="$(git rev-parse --show-toplevel)"

case "$mode" in
    staged)
        temp_dir="$(mktemp -d)"
        git checkout-index --all --prefix="$temp_dir/"
        scan_root="$temp_dir"
        context="the staged tree"
        ;;
    working-tree)
        scan_root="$repo_root"
        context="the working tree"
        ;;
    range)
        temp_dir="$(mktemp -d)"
        git archive "$head_ref" | tar -x -C "$temp_dir"
        scan_root="$temp_dir"
        context="the $head_ref tree"
        ;;
esac

baseline_file="$scan_root/tools/reachability-baseline.txt"
if [[ ! -f "$baseline_file" ]]; then
    echo "error: missing reachability baseline at $baseline_file" >&2
    exit 2
fi

rows_file="$(mktemp)"
found_file="$(mktemp)"
expected_file="$(mktemp)"
unexpected_file="$(mktemp)"
stale_file="$(mktemp)"

SCAN_ROOT="$scan_root" perl <<'PERL' >"$rows_file"
use strict;
use warnings;

my $root = $ENV{SCAN_ROOT} // die "SCAN_ROOT is required\n";
my $gpui = "$root/crates/scribe-client/src";

sub slurp {
    my ($path) = @_;
    open my $fh, '<', $path or die "open $path: $!\n";
    local $/;
    my $text = <$fh>;
    close $fh;
    return $text;
}

# Strip character literals, string literals and line comments so brace/paren
# counting is not thrown off by punctuation inside doc comments or format
# strings.
#
# Character literals go first and on their own: a `'"'` literal carries a lone
# double quote, which would otherwise open a string the string-literal pass
# then closes somewhere far away, swallowing whole declarations.
sub strip_noise {
    my ($text) = @_;
    $text =~ s{'(?:[^'\\]|\\.)'}{''}gs;
    $text =~ s{"(?:[^"\\]|\\.)*"}{""}gs;
    $text =~ s{//[^\n]*}{}g;
    return $text;
}

# ── Library modules vs the binary's import closure ──────────────────────
my $lib = slurp("$gpui/lib.rs");
my @modules = $lib =~ /^pub mod (\w+);/gm;
die "reachability: no `pub mod` entries in lib.rs\n" unless @modules;
my %is_module = map { $_ => 1 } @modules;

my $main_src = slurp("$gpui/main.rs");
my @live_files = ('main.rs');
for my $submodule ($main_src =~ /^mod (\w+);/gm) {
    if (-f "$gpui/$submodule.rs") {
        push @live_files, "$submodule.rs";
    } elsif (-f "$gpui/$submodule/mod.rs") {
        push @live_files, "$submodule/mod.rs";
    } else {
        die "reachability: cannot resolve binary submodule $submodule\n";
    }
}

my $live = strip_noise(join "\n", map { slurp("$gpui/$_") } @live_files);
my %wired;
my @pending;
my $use_tree = qr/
    scribe_client::(?<external_tail>(?&BRACE)|\w+)
    (?(DEFINE)(?<BRACE>\{(?:[^{}]++|(?&BRACE))*\}))
/x;
while ($live =~ /$use_tree/g) {
    my $tail = $+{external_tail};
    for my $module (grep { $is_module{$_} } ($tail =~ /([a-z][a-z0-9_]*)/g)) {
        next if $wired{$module};
        $wired{$module} = 1;
        push @pending, $module;
    }
}

# Follow top-level library-module references from the binary's direct imports.
# Without this closure, a production dependency such as
# `main -> color -> palette` is incorrectly reported as an unwired module.
my $module_path = qr/
    (?:crate|scribe_client)::(?<module_tail>(?&BRACE)|\w+)
    (?(DEFINE)(?<BRACE>\{(?:[^{}]++|(?&BRACE))*\}))
/x;
while (defined(my $module = shift @pending)) {
    my $module_file;
    if (-f "$gpui/$module.rs") {
        $module_file = "$gpui/$module.rs";
    } elsif (-f "$gpui/$module/mod.rs") {
        $module_file = "$gpui/$module/mod.rs";
    } else {
        die "reachability: cannot resolve library module $module\n";
    }

    my $module_src = strip_noise(slurp($module_file));
    while ($module_src =~ /$module_path/g) {
        my $tail = $+{module_tail};
        for my $dependency (
            grep { $is_module{$_} } ($tail =~ /([a-z][a-z0-9_]*)/g)
        ) {
            next if $wired{$dependency};
            $wired{$dependency} = 1;
            push @pending, $dependency;
        }
    }
}
for my $module (@modules) {
    printf "module\t%s\t%s\n", $module, ($wired{$module} ? 'wired' : 'unwired');
}
PERL

count_rows() {
    grep -cE "^module	[^	]+	$1\$" "$rows_file" || true
}

echo "reachability: $(count_rows wired)/$(count_rows '(wired|unwired)') modules wired"

awk -F '\t' '$3 == "unwired" { print "unwired-module " $2 }' "$rows_file" | sort >"$found_file"

# The baseline holds `unwired-module <name>` lines and comments, nothing else.
# Anything else is a leftover of the retired count and message entries (most
# likely from a merge), and silently ignoring it would hide that.
unknown_lines="$(grep -vE '^(#.*|[[:space:]]*|unwired-module [a-z][a-z0-9_]*)$' "$baseline_file" || true)"
if [[ -n "$unknown_lines" ]]; then
    {
        echo "tools/reachability-baseline.txt has lines this check does not read:"
        printf '%s\n' "$unknown_lines" | sed 's/^/  /'
        echo
        echo "Only \`unwired-module <name>\` lines belong there. The \`counts\` lines and"
        echo "the unhandled-server-message / unhandled-layout-action entries were"
        echo "retired when rustc took over those checks: delete them."
    } >&2
    exit 1
fi

grep -E '^unwired-module ' "$baseline_file" | sort >"$expected_file" || true

comm -23 "$found_file" "$expected_file" >"$unexpected_file" || true
comm -13 "$found_file" "$expected_file" >"$stale_file" || true

if [[ ! -s "$unexpected_file" && ! -s "$stale_file" ]]; then
    exit 0
fi

{
    echo "GPUI client module reachability drifted from the baseline in $context."
    echo

    if [[ -s "$unexpected_file" ]]; then
        echo "Library modules the scribe-client binary never imports:"
        sed 's/^/  /' "$unexpected_file"
        echo
        echo "Import the module from the live path. If it is deliberately not wired"
        echo "yet, add the line to tools/reachability-baseline.txt and say there"
        echo "which bead will wire it."
        echo
    fi

    if [[ -s "$stale_file" ]]; then
        echo "Now reachable, so the baseline is stale — delete these lines:"
        sed 's/^/  /' "$stale_file"
    fi
} >&2

exit 1
