// generate-scalar-encoding-fixtures exports exact XOR/XOR2 appender bytes.
// Run from Prometheus commit bd517f6636ce1b6263dada9dfecb3fe92c84d96f.
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"os/exec"
	"strconv"
	"strings"

	"github.com/prometheus/prometheus/tsdb/chunkenc"
)

func must(err error) {
	if err != nil {
		panic(err)
	}
}

type point struct {
	Start int64  `json:"start"`
	Time  int64  `json:"time"`
	Bits  string `json:"bits"`
}
type snapshot struct {
	Count int    `json:"count"`
	Hex   string `json:"hex"`
}
type testcase struct {
	Name      string     `json:"name"`
	Encoding  uint8      `json:"encoding"`
	Points    []point    `json:"points"`
	Snapshots []snapshot `json:"snapshots"`
}

func p(st, t int64, bits uint64) point { return point{st, t, fmt.Sprintf("%016x", bits)} }
func main() {
	if len(os.Args) != 3 {
		panic("usage: go run generate-scalar-encoding-fixtures.go SCALAR_SIZES_JSON OUTPUT_JSON")
	}
	rev, err := exec.Command("git", "rev-parse", "HEAD").Output()
	must(err)
	if strings.TrimSpace(string(rev)) != "bd517f6636ce1b6263dada9dfecb3fe92c84d96f" {
		panic("unexpected Go revision")
	}
	input, err := os.ReadFile(os.Args[1])
	must(err)
	var cases []testcase
	must(json.Unmarshal(input, &cases))
	// 1 is chunkenc.EncXOR and 4 is chunkenc.EncXOR2.
	for _, enc := range []uint8{1, 4} {
		add := func(name string, points []point) {
			cases = append(cases, testcase{Name: name, Encoding: enc, Points: points})
		}
		add("empty", []point{})
		add("min-to-max", []point{p(math.MaxInt64, math.MinInt64, 0), p(math.MinInt64, -1, 1), p(-1, math.MaxInt64, math.MaxUint64)})
		// The start timestamp is far from the previous timestamp here, unlike in
		// min-to-max, where they are equal from the second sample on.
		add("min-to-max-direct", []point{p(math.MaxInt64, math.MinInt64, 0), p(-1, math.MaxInt64, math.MaxUint64)})
		add("full-unsigned-delta", []point{p(1, math.MinInt64, 0), p(math.MinInt64, math.MaxInt64, 0), p(math.MaxInt64, math.MaxInt64, 1)})
		add("max-first", []point{p(math.MinInt64, math.MaxInt64, 0x7ff0000000000002)})
		var points []point
		var t int64
		delta := int64(1 << 40)
		values := []uint64{
			0,
			1,
			1, // Repeated value exercises dod != 0 with unchanged value.
			math.Float64bits(math.Inf(1)),
			math.Float64bits(math.Inf(-1)),
			0x7ff0000000000002,
			math.Float64bits(math.Inf(-1)), // Returns to the value before the stale marker.
			0x7ff0000000000002,             // Followed by a changed value.
			0x8000000000000000,
			0x7ff8000000001234,
		}
		for _, dod := range []int64{0, -4097, -4096, -4095, 4095, 4096, -8192, -8191, 8192, 8193, -65536, -65535, 65536, 65537, -524289, -524288, -524287, 524287, 524288, 524289, 1 << 32, -1 << 32} {
			for _, value := range values {
				delta += dod
				t += delta
				points = append(points, p(0, t, value))
			}
		}
		add("timestamp-buckets", points)

		// Sweep narrow-to-wide so classic XOR does not lock its window to (0, 0) on
		// the first delta.
		points = nil
		t = 0
		var value uint64
		for leading := 63; leading >= 0; leading-- {
			for trailing := 63 - leading; trailing >= 0; trailing-- {
				d := uint64(1)<<uint(63-leading) | uint64(1)<<uint(trailing)
				for _, mask := range []uint64{d, d, 0, d >> 1, d << 1} {
					value ^= mask
					t += int64(1 + (trailing % 3))
					points = append(points, p(0, t, value))
				}
			}
		}
		add("value-windows", points)

		// Strictly widening sweep guarantees all 64 sigbits widths (1..64) are
		// emitted as new windows in classic XOR as well as XOR2.
		points = []point{p(0, 0, 0)}
		t = 0
		value = 0
		for sigbits := 1; sigbits <= 33; sigbits++ {
			trailing := 33 - sigbits
			d := uint64(1)<<32 | uint64(1)<<uint(trailing)
			value ^= d
			t += 10
			points = append(points, p(0, t, value))
		}
		for sigbits := 34; sigbits <= 64; sigbits++ {
			leading := 64 - sigbits
			d := uint64(1)<<uint(63-leading) | 1
			value ^= d
			t += 10
			points = append(points, p(0, t, value))
		}
		add("sigbits-sweep", points)

		if enc == 4 {
			// Exercise XOR2 window union_extra (<=5 on dod==0, <=6 on dod!=0) and
			// reuse-vs-narrowing (<=11 on dod==0, <=12 on dod!=0) boundaries.
			points = []point{p(0, 0, 0), p(0, 100, 0)}
			t = 100
			tDelta := int64(100)
			value = 0
			emit := func(mask uint64, dod int64) {
				tDelta += dod
				t += tDelta
				value ^= mask
				points = append(points, p(0, t, value))
			}
			resetWindow := func(leading, trailing uint) {
				// First set window to (0, 0), then jump to (leading, trailing) which
				// exceeds the reuse threshold (leading+trailing > 12) and avoids union.
				emit(uint64(1)<<63|1, 0)
				emit(uint64(1)<<(63-leading)|uint64(1)<<trailing, 0)
			}
			for _, dod := range []int64{0, 7} {
				for _, extra := range []uint{4, 5, 6, 7} {
					// Widen left by 1, narrow right by extra => union_extra == extra.
					resetWindow(20, 20)
					emit(uint64(1)<<(63-19)|uint64(1)<<(20+extra), dod)
					// Widen right by 1, narrow left by extra => union_extra == extra.
					resetWindow(20, 20)
					emit(uint64(1)<<(63-(20+extra))|uint64(1)<<19, dod)
				}
				for _, extra := range []uint{10, 11, 12, 13} {
					// Subset window narrower by extra bits => reuse vs replace boundary.
					resetWindow(10, 10)
					emit(uint64(1)<<(63-(10+extra))|uint64(1)<<10, dod)
				}
			}
			add("xor2-window-heuristics", points)

			// Prepend two warm-up points so sample 0 (PutVarint) and sample 1
			// (initial stDiff=0) activate per-sample ST deltas before width=3's
			// change=-4 and change=-3.
			points = []point{p(9980, 9990, 0), p(9990, 10000, 1)}
			t = 10000
			difference := int64(0)
			for _, width := range []uint{3, 6, 9, 12, 18, 25, 56, 63} {
				mid := int64(1) << (width - 1)
				for _, change := range []int64{-mid, -mid + 1, -1, 0, 1, mid, mid + 1} {
					difference += change
					points = append(points, p(t-difference, t+10, uint64(len(points))))
					t += 10
				}
			}
			add("start-difference-buckets", points)

			for _, first := range []int{1, 2, 126, 127, 128, 129, 254} {
				for _, initial := range []int64{0, -10} {
					points = nil
					for i := 0; i < 260; i++ {
						st := initial
						if i >= first {
							st = int64((i-first)%5) + 1
						}
						points = append(points, p(st, int64(i), uint64(i%3)))
					}
					add(fmt.Sprintf("first-start-change-%d-initial-%d", first, initial), points)
				}
			}
		}

		points = nil
		for i := 0; i < math.MaxUint16; i++ {
			points = append(points, p(0, int64(i), 0))
		}
		add("capacity", points)
	}
	for i := range cases {
		c := &cases[i]
		chunk, err := chunkenc.NewEmptyChunk(chunkenc.Encoding(c.Encoding))
		must(err)
		app, err := chunk.Appender()
		must(err)
		c.Snapshots = []snapshot{{0, hex.EncodeToString(chunk.Bytes())}}
		for j, point := range c.Points {
			bits, err := strconv.ParseUint(point.Bits, 16, 64)
			must(err)
			app.Append(point.Start, point.Time, math.Float64frombits(bits))
			n := j + 1
			keep := n <= 16 || n == 126 || n == 127 || n == 128 || n == 129 || n == len(c.Points)
			if c.Name != "capacity" {
				keep = keep || (len(c.Points) <= 260) || n%127 == 0
			}
			if keep {
				c.Snapshots = append(c.Snapshots, snapshot{n, hex.EncodeToString(chunk.Bytes())})
			}
		}
		if c.Name == "capacity" {
			func() {
				defer func() {
					if recover() == nil {
						panic("Go accepted an overflowing scalar chunk")
					}
				}()
				app.Append(0, math.MaxInt64, 0)
			}()
		}
	}
	out, err := os.Create(os.Args[2])
	must(err)
	_, err = out.WriteString("[\n")
	must(err)
	for i, c := range cases {
		if i > 0 {
			_, err = out.WriteString(",\n")
			must(err)
		}
		data, err := json.Marshal(c)
		must(err)
		_, err = out.Write(data)
		must(err)
	}
	_, err = out.WriteString("\n]\n")
	must(err)
	must(out.Close())
}
