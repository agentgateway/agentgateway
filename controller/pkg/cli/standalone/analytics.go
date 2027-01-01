package standalone

import (
	"cmp"
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strings"
	"text/tabwriter"
	"time"

	"github.com/spf13/cobra"
)

type analyticsRow struct {
	Distributions    map[string]map[int]int64 `json:"distributions"`
	Start            string                   `json:"start"`
	Group            map[string]any           `json:"group"`
	Requests         int64                    `json:"requests"`
	Errors           int64                    `json:"errors"`
	TotalTokens      int64                    `json:"totalTokens"`
	Cost             float64                  `json:"cost"`
	InputTokens      int64                    `json:"inputTokens"`
	CacheReadTokens  int64                    `json:"cacheReadTokens"`
	TTFTRequests     int64                    `json:"ttftRequests"`
	TTFTMs           float64                  `json:"ttftMs"`
	GenerationTokens int64                    `json:"generationTokens"`
	GenerationMs     float64                  `json:"generationMs"`
}

func (r *analyticsRow) add(o analyticsRow) {
	r.Requests += o.Requests
	r.Errors += o.Errors
	r.TotalTokens += o.TotalTokens
	r.Cost += o.Cost
	r.InputTokens += o.InputTokens
	r.CacheReadTokens += o.CacheReadTokens
	r.TTFTRequests += o.TTFTRequests
	r.TTFTMs += o.TTFTMs
	r.GenerationTokens += o.GenerationTokens
	r.GenerationMs += o.GenerationMs
	for name, counts := range o.Distributions {
		if r.Distributions == nil {
			r.Distributions = make(map[string]map[int]int64)
		}
		if r.Distributions[name] == nil {
			r.Distributions[name] = make(map[int]int64)
		}
		for bound, count := range counts {
			r.Distributions[name][bound] += count
		}
	}
}

func (r analyticsRow) cells(distributions bool) []string {
	ttft, tps, cache := "-", "-", "-"
	if r.TTFTRequests > 0 {
		ttft = time.Duration(r.TTFTMs / float64(r.TTFTRequests) * float64(time.Millisecond)).Round(time.Millisecond).String()
	}
	if r.GenerationMs > 0 {
		tps = fmt.Sprintf("%.0f", float64(r.GenerationTokens)/r.GenerationMs*1000)
	}
	if r.InputTokens > 0 {
		cache = fmt.Sprintf("%.1f%%", float64(r.CacheReadTokens)/float64(r.InputTokens)*100)
	}
	cells := []string{
		fmt.Sprint(r.Requests), fmt.Sprint(r.Errors), fmt.Sprint(r.TotalTokens), fmt.Sprintf("$%.6f", r.Cost),
		ttft, tps, cache,
	}
	if distributions {
		for _, name := range []string{"ttft", "outputTokensPerSecond"} {
			counts := r.Distributions[name]
			var bins []string
			for _, bound := range slices.Sorted(maps.Keys(counts)) {
				bins = append(bins, fmt.Sprintf("%d=%d", bound, counts[bound]))
			}
			if len(bins) == 0 {
				bins = []string{"-"}
			}
			cells = append(cells, strings.Join(bins, " "))
		}
	}
	return cells
}

// groupByFields maps --by names to the server's groupBy fields. Any other name groups by that log attribute.
var groupByFields = map[string]string{
	"provider":       "provider",
	"model":          "requestModel",
	"response-model": "responseModel",
	"status":         "httpStatus",
}

func analyticsCommand(c *client) *cobra.Command {
	var (
		output        string
		by            []string
		distributions bool
		since         time.Duration
		interval      time.Duration
		filters       logFilters
	)
	cmd := &cobra.Command{
		Use:   "analytics",
		Short: "Summarize request counts, tokens, cost, and latency",
		Long: `Summarize request counts, tokens, cost, and latency from the request log database.

--by groups results by provider, model, response-model, status, or any logged attribute such as agentgateway.user.
Histograms show lower_bound=count for each group and interval. Use --distributions=false to omit them.
--interval breaks results down over time.`,
		Example: `  agctl standalone analytics
  agctl standalone analytics --by provider,model --since 168h
  agctl standalone analytics --by agentgateway.user --provider openai
  agctl standalone analytics --by model --since 6h --interval 1h
  agctl standalone analytics --distributions=false`,
		Args:         cobra.NoArgs,
		SilenceUsage: true,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if interval < 0 || interval%time.Second != 0 {
				return fmt.Errorf("--interval must be a non-negative whole number of seconds")
			}
			from := time.Now().Add(-since)
			body := map[string]any{
				"timeRange": map[string]any{"from": from.UTC().Format(time.RFC3339)},
				"filters":   filters,
			}
			if interval > 0 {
				body["bucketSeconds"] = int64(interval / time.Second)
			} else {
				body["bucketCount"] = 1
			}
			groupBy := []map[string]string{}
			var keys []string
			for _, name := range by {
				if field, found := groupByFields[name]; found {
					groupBy = append(groupBy, map[string]string{"field": field})
					keys = append(keys, field)
				} else {
					groupBy = append(groupBy, map[string]string{"field": "attributes", "key": name})
					keys = append(keys, name)
				}
			}
			body["groupBy"] = groupBy
			if distributions {
				body["includeDistributions"] = true
			}

			var raw json.RawMessage
			if err := c.do(cmd.Context(), http.MethodPost, "/api/logs/analytics/summary", body, &raw); err != nil {
				return err
			}
			if output != "table" {
				return printRaw(cmd.OutOrStdout(), raw, output)
			}
			var result struct {
				Buckets []analyticsRow `json:"buckets"`
				Groups  []analyticsRow `json:"groups"`
			}
			if err := json.Unmarshal(raw, &result); err != nil {
				return fmt.Errorf("decode response: %w", err)
			}

			rows := result.Buckets
			if interval == 0 {
				rows = result.Groups
				slices.SortStableFunc(rows, func(a, b analyticsRow) int {
					return cmp.Or(cmp.Compare(b.Cost, a.Cost), cmp.Compare(b.Requests, a.Requests))
				})
			}
			var header []string
			if interval > 0 {
				header = append(header, "TIME")
			}
			for _, name := range by {
				header = append(header, strings.ToUpper(name))
			}
			metrics := []string{"REQUESTS", "ERRORS", "TOKENS", "COST", "AVG TTFT", "TOK/S", "CACHE HIT"}
			if distributions {
				metrics = append(metrics, "TTFT (ms)", "SPEED (tok/s)")
			}
			header = append(header, metrics...)

			tw := tabwriter.NewWriter(cmd.OutOrStdout(), 0, 4, 2, ' ', 0)
			fmt.Fprintln(tw, strings.Join(header, "\t"))
			var total analyticsRow
			for _, r := range rows {
				total.add(r)
				if len(by) == 0 && interval == 0 {
					continue
				}
				var cells []string
				if interval > 0 {
					start := r.Start
					if t, err := time.Parse(time.RFC3339Nano, r.Start); err == nil {
						start = t.Local().Format(time.DateTime)
					}
					cells = append(cells, start)
				}
				for _, key := range keys {
					value := "-"
					if v := r.Group[key]; v != nil {
						value = fmt.Sprint(v)
					}
					cells = append(cells, value)
				}
				cells = append(cells, r.cells(distributions)...)
				fmt.Fprintln(tw, strings.Join(cells, "\t"))
			}
			if len(rows) != 1 || len(by) == 0 {
				cells := make([]string, len(header)-len(metrics), len(header))
				if len(cells) > 0 {
					cells[0] = "TOTAL"
				}
				cells = append(cells, total.cells(distributions)...)
				fmt.Fprintln(tw, strings.Join(cells, "\t"))
			}
			return tw.Flush()
		},
	}
	cmd.Flags().StringVarP(&output, "output", "o", "table", "Output format: table, yaml, or json")
	cmd.Flags().BoolVar(&distributions, "distributions", true, "Include time to first token (ms) and output speed (tokens/s) histograms")
	cmd.Flags().StringSliceVar(&by, "by", nil, "Group by provider, model, response-model, status, or a log attribute (repeatable)")
	cmd.Flags().DurationVar(&since, "since", 24*time.Hour, "Summarize requests newer than a relative duration")
	cmd.Flags().DurationVar(&interval, "interval", 0, "Break results down into buckets of this duration")
	filters.addFlags(cmd)
	_ = cmd.RegisterFlagCompletionFunc("output", cobra.FixedCompletions([]string{"table", "yaml", "json"}, cobra.ShellCompDirectiveNoFileComp))
	_ = cmd.RegisterFlagCompletionFunc("by", cobra.FixedCompletions([]string{
		"provider", "model", "response-model", "status", "agentgateway.user", "agentgateway.group", "user_agent.name",
	}, cobra.ShellCompDirectiveNoFileComp))
	return cmd
}
