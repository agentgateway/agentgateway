# Go records tool durations in nanoseconds. A cache hit has no CmdReal.
def duration: if . > 0 then "\(. / 1e6 | round / 1000)s" else "—" end;
def short: ltrimstr("github.com/agentgateway/agentgateway/");

# Use the durations and cache markers printed by go test.
INDEX(
  $log | split("\n")[]
  | capture("^(?<status>ok|FAIL)\\s+(?<pkg>\\S+)\\s+(?<time>[0-9.]+s|\\(cached\\))")
  | if .status == "FAIL" then .time = "**FAIL** \(.time)" else . end;
  .pkg
) as $tests
| . as $graph
| "## Go test timings",
  "Compile includes the package, its tests and the generated test main. Times can overlap. A dash means no recorded tool time.\n",
  "| Package | Compile | Link | Test |",
  "| --- | ---: | ---: | ---: |",
  ([
    .[] | select(.Mode == "link" and (.Package | endswith(".test")))
    | .Package as $binary
    | ($binary | rtrimstr(".test")) as $pkg
    # Follow this binary's dependencies to exclude variants built for other tests.
    | [.Deps[] | $graph[.] | select(.Mode == "build")
       | select(.Package == $pkg or .Package == ($pkg + "_test") or .Package == $binary)
       | .CmdReal] as $builds
    | {pkg: $pkg, compile: ($builds | add // 0), link: (.CmdReal // 0)}
  ] | sort_by(-.compile, -.link, .pkg)[]
    | "| `\(.pkg | short)` | \(.compile | duration) | \(.link | duration) | \($tests[.pkg].time // "—") |"),
  "\n### Top 10 packages by total compile time, including dependencies\n",
  ([.[] | select(.Mode == "build" and .CmdReal > 0)]
   | group_by(.Package)
   | map({pkg: .[0].Package, count: length, total: (map(.CmdReal) | add)})
   | if length == 0 then "No compiler runs recorded." else
       "| Package | Compilations | Total |",
       "| --- | ---: | ---: |",
       (sort_by(-.total)[:10][] | "| `\(.pkg | short)` | \(.count) | \(.total | duration) |")
     end)
