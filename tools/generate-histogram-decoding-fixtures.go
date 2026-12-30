// generate-histogram-decoding-fixtures emits integer native histogram chunk
// payloads with the samples that Go's iterator decodes from them.
// Run from Prometheus commit bd517f6636ce1b6263dada9dfecb3fe92c84d96f.
// go run /path/to/tsdb.rs/tools/generate-histogram-decoding-fixtures.go > /path/to/tsdb.rs/testdata/histogram-decoding.json
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"os/exec"
	"slices"
	"strings"

	"github.com/prometheus/prometheus/model/histogram"
	"github.com/prometheus/prometheus/model/value"
	"github.com/prometheus/prometheus/tsdb/chunkenc"
)

const commit = "bd517f6636ce1b6263dada9dfecb3fe92c84d96f"

type point struct {
	st, t int64
	h     *histogram.Histogram
}

// sample has floats as hexadecimal IEEE 754 bits.
type sample struct {
	Timestamp       int64            `json:"timestamp"`
	Start           int64            `json:"start"`
	Hint            uint8            `json:"hint"`
	Schema          int32            `json:"schema"`
	ZeroThreshold   string           `json:"zero_threshold"`
	ZeroCount       uint64           `json:"zero_count"`
	Count           uint64           `json:"count"`
	Sum             string           `json:"sum"`
	PositiveSpans   []histogram.Span `json:"positive_spans"`
	NegativeSpans   []histogram.Span `json:"negative_spans"`
	PositiveBuckets []int64          `json:"positive_buckets"`
	NegativeBuckets []int64          `json:"negative_buckets"`
	CustomValues    []string         `json:"custom_values"`
}

type fixture struct {
	Name     string   `json:"name"`
	Encoding uint8    `json:"encoding"`
	Hex      string   `json:"hex"`
	Samples  []sample `json:"samples"`
}

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func bits(v float64) string { return fmt.Sprintf("%016x", math.Float64bits(v)) }

// list copies a slice, so that JSON has [] and not null.
func list[T any](v []T) []T { return append([]T{}, v...) }

func encode(name string, enc chunkenc.Encoding, points []point) fixture {
	c, err := chunkenc.NewEmptyChunk(enc)
	must(err)
	app, err := c.Appender()
	must(err)
	// Go ignores the "not reset" hint of a first sample, and only writes that
	// header when it can compare the sample with the chunk before.
	var prev chunkenc.Appender
	if len(points) > 0 && points[0].h.CounterResetHint == histogram.NotCounterReset {
		before, err := chunkenc.NewEmptyChunk(enc)
		must(err)
		prev, err = before.Appender()
		must(err)
		_, _, prev, err = prev.AppendHistogram(nil, points[0].st, points[0].t-1, points[0].h.Copy(), true)
		must(err)
	}
	for i, p := range points {
		// Reopening the chunk also checks that Go can read what it wrote.
		if i%10 == 9 {
			app, err = c.Appender()
			must(err)
		}
		_, _, app, err = app.AppendHistogram(prev, p.st, p.t, p.h.Copy(), true)
		must(err)
	}
	f := read(name, c)
	if len(f.Samples) != len(points) {
		panic("Go decoded a different number of samples")
	}
	return f
}

func read(name string, c chunkenc.Chunk) fixture {
	f := fixture{Name: name, Encoding: uint8(c.Encoding()), Hex: hex.EncodeToString(c.Bytes()), Samples: []sample{}}
	it := c.Iterator(nil)
	for it.Next() == chunkenc.ValHistogram {
		t, h := it.AtHistogram(nil)
		custom := []string{}
		for _, v := range h.CustomValues {
			custom = append(custom, bits(v))
		}
		f.Samples = append(f.Samples, sample{
			t, it.AtST(), uint8(h.CounterResetHint), h.Schema, bits(h.ZeroThreshold), h.ZeroCount, h.Count, bits(h.Sum),
			list(h.PositiveSpans), list(h.NegativeSpans), list(h.PositiveBuckets), list(h.NegativeBuckets), custom,
		})
	}
	must(it.Err())
	return f
}

// series grows a counter histogram: every bucket gains between 0 and 7
// observations per sample, 15 seconds apart with some jitter.
func series(n int, schema int32, positive, negative []histogram.Span, custom []float64) []point {
	seed := uint64(0x5eedc0de)
	next := func(limit uint64) int64 {
		seed = seed*6364136223846793005 + 1442695040888963407
		return int64((seed >> 33) % limit)
	}
	counts := func(spans []histogram.Span) []int64 {
		total := 0
		for _, s := range spans {
			total += int(s.Length)
		}
		return make([]int64, total)
	}
	pc, nc := counts(positive), counts(negative)
	h := histogram.Histogram{Schema: schema, PositiveSpans: positive, NegativeSpans: negative, CustomValues: custom}
	if custom == nil {
		h.ZeroThreshold = math.Ldexp(1, -128)
	}
	var out []point
	t := int64(1_700_000_000_000)
	for range n {
		grow := func(counts []int64) []int64 {
			deltas := make([]int64, len(counts))
			last := int64(0)
			for i := range counts {
				d := next(8)
				counts[i] += d
				h.Count += uint64(d)
				h.Sum += float64(d) * 0.25 * float64(i+1)
				deltas[i] = counts[i] - last
				last = counts[i]
			}
			return deltas
		}
		h.PositiveBuckets, h.NegativeBuckets = grow(pc), grow(nc)
		if custom == nil {
			zeros := uint64(next(3))
			h.ZeroCount += zeros
			h.Count += zeros
		}
		t += 15_000 + next(20)
		out = append(out, point{t - 60_000 - next(3), t, h.Copy()})
	}
	return out
}

func main() {
	head, err := exec.Command("git", "rev-parse", "HEAD").Output()
	if err != nil || strings.TrimSpace(string(head)) != commit {
		panic("unexpected Prometheus checkout")
	}
	stale := math.Float64frombits(value.StaleNaN)
	spans := []histogram.Span{{Offset: -3, Length: 2}, {Offset: 2, Length: 7}, {Offset: 0, Length: 0}, {Offset: 70, Length: 4}}
	negative := []histogram.Span{{Offset: 5, Length: 6}}
	bounds := []float64{-1, 0, 0.001, 0.25, 1, 33554.430, 33554.431, math.Pi}
	customSpans := []histogram.Span{{Offset: 0, Length: 3}, {Offset: 1, Length: 5}}

	var out []fixture
	for _, enc := range []chunkenc.Encoding{chunkenc.EncHistogram, chunkenc.EncHistogramST} {
		add := func(name string, points []point) { out = append(out, encode(name, enc, points)) }

		add("empty", nil)
		for hint, name := range []string{"unknown", "reset", "not_reset", "gauge"} {
			points := series(3, 1, spans, negative, nil)
			for i := range points {
				points[i].h.CounterResetHint = histogram.CounterResetHint(hint)
				if i > 0 && histogram.CounterResetHint(hint) == histogram.CounterReset {
					points[i].h.CounterResetHint = histogram.UnknownCounterReset
				}
			}
			add("hint_"+name, points)
		}
		if enc == chunkenc.EncHistogram {
			// The low six bits of this header are unused, and Go ignores them.
			for _, header := range []byte{0x3f, 0x7f, 0xbf, 0xc1, 0xff} {
				payload, err := hex.DecodeString(encode("", enc, series(3, 1, spans, negative, nil)).Hex)
				must(err)
				payload[2] = header
				c, err := chunkenc.FromData(enc, payload)
				must(err)
				out = append(out, read(fmt.Sprintf("header_%02x", header), c))
			}
		} else {
			// There they are the high bits of the sample count.
			for hint, name := range []string{"unknown", "reset", "not_reset", "gauge"} {
				points := series(300, 1, nil, nil, nil)
				for i := range points {
					points[i].h.CounterResetHint = histogram.UnknownCounterReset
					if i == 0 || histogram.CounterResetHint(hint) == histogram.GaugeType {
						points[i].h.CounterResetHint = histogram.CounterResetHint(hint)
					}
				}
				add("hint_"+name+"_300", points)
			}
		}
		// Schemas from 9 are reserved, and reduced to 8 when read.
		for _, schema := range []int32{-9, -4, 0, 8, 9, 10, 20, 39, 40, 52} {
			add(fmt.Sprintf("schema_%d", schema), series(3, schema, spans, negative, nil))
		}
		// Bucket indexes beyond int32 wrap, and Go drops buckets going backwards.
		for _, schema := range []int32{9, 52} {
			add(fmt.Sprintf("schema_%d_index_wraps", schema), series(3, schema, []histogram.Span{
				{Offset: math.MaxInt32 - 1, Length: 2}, {Offset: 1, Length: 1}, {Offset: math.MaxInt32, Length: 1}, {Offset: 1_073_741_830, Length: 1},
			}, []histogram.Span{{Offset: math.MaxInt32 - 2, Length: 6}}, nil))
		}
		add("custom_bounds", series(3, histogram.CustomBucketsSchema, customSpans, nil, bounds))
		add("no_buckets", series(3, 3, nil, nil, nil))
		for i, threshold := range []float64{0, math.Copysign(0, -1), math.Ldexp(1, -244), math.Ldexp(1, -243), 1, math.Ldexp(1, 10), math.Ldexp(1, 11), 0.1, math.Inf(1)} {
			points := series(2, 1, spans, nil, nil)
			for _, p := range points {
				p.h.ZeroThreshold = threshold
			}
			add(fmt.Sprintf("zero_threshold_%d", i), points)
		}

		points := series(4, 1, spans, negative, nil)
		points[2].h, points[3].h = &histogram.Histogram{Sum: stale}, &histogram.Histogram{Sum: stale}
		add("stale_last", points)
		points = series(3, 1, spans, negative, nil)
		for i := range points {
			points[i].h = &histogram.Histogram{Sum: stale}
		}
		add("stale_first", points)

		// Gauges can take any value: cover every varbit width and sum window.
		// Timestamps take the same values, sorted.
		points = nil
		var timestamps []int64
		for i := range 64 {
			for _, v := range []int64{1 << i, -(1 << i), 1<<i - 1} {
				h := &histogram.Histogram{
					CounterResetHint: histogram.GaugeType, Count: uint64(v), ZeroCount: uint64(-v), Sum: math.Float64frombits(uint64(v)),
					PositiveSpans: []histogram.Span{{Offset: 0, Length: 2}}, NegativeSpans: []histogram.Span{{Offset: 0, Length: 1}},
					PositiveBuckets: []int64{v, -v}, NegativeBuckets: []int64{v / 3},
				}
				if value.IsStaleNaN(h.Sum) {
					h.Sum = 0
				}
				points = append(points, point{h: h})
				timestamps = append(timestamps, v)
			}
		}
		slices.Sort(timestamps)
		for i, t := range timestamps {
			points[i].st, points[i].t = t/7, t
		}
		add("gauge_every_width", points)

		if enc == chunkenc.EncHistogramST {
			// The start timestamp header counts at most 127 unchanged samples.
			for _, change := range []int{0, 1, 2, 126, 127, 128, 140} {
				points := series(140, 0, nil, nil, nil)
				for i := range points {
					points[i].st = -100
					if i >= change {
						points[i].st = points[i].t - int64(i)
					}
				}
				add(fmt.Sprintf("start_changes_at_%d", change), points)
			}
			points = series(5, 0, nil, nil, nil)
			for i := range points {
				points[i].st = 0
			}
			points[3].st = points[3].t - 7
			add("start_unknown_then_known_then_unknown", points)
		}

		// Also used by benches/histogram_decode.rs.
		add("exponential_120", series(120, 3, spans, negative, nil))
		add("custom_120", series(120, histogram.CustomBucketsSchema, customSpans, nil, bounds))
		add("reserved_120", series(120, 10, spans, negative, nil))
	}

	// One case per line keeps the uncompressed file readable.
	fmt.Println("[")
	for i, f := range out {
		line, err := json.Marshal(f)
		must(err)
		if i < len(out)-1 {
			line = append(line, ',')
		}
		_, err = fmt.Println(string(line))
		must(err)
	}
	fmt.Println("]")
	fmt.Fprintf(os.Stderr, "%d cases\n", len(out))
}
