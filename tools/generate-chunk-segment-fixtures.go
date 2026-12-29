// generate-chunk-segment-fixtures writes a block segment and reads its records
// back through Go's immutable chunk reader. See testdata/README.md.
// Run from Prometheus commit bd517f6636ce1b6263dada9dfecb3fe92c84d96f:
// go run /path/to/tsdb.rs/tools/generate-chunk-segment-fixtures.go /path/to/tsdb.rs/testdata/chunk-segment
package main

import (
	"encoding/hex"
	"encoding/json"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/prometheus/prometheus/tsdb/chunkenc"
	"github.com/prometheus/prometheus/tsdb/chunks"
)

func must(err error) {
	if err != nil {
		panic(err)
	}
}

type record struct {
	Offset   int    `json:"offset"`
	Encoding byte   `json:"encoding"`
	Count    int    `json:"count"`
	Payload  string `json:"payload"`
}

func main() {
	if len(os.Args) != 2 {
		panic("usage: go run generate-chunk-segment-fixtures.go OUTPUT_DIRECTORY")
	}
	rev, err := exec.Command("git", "rev-parse", "HEAD").Output()
	if err != nil || strings.TrimSpace(string(rev)) != "bd517f6636ce1b6263dada9dfecb3fe92c84d96f" {
		panic("unexpected Prometheus checkout")
	}
	out := os.Args[1]
	dir, err := os.MkdirTemp("", "chunk-segment-*")
	must(err)
	defer os.RemoveAll(dir)

	// A header-only payload, special values, a two-byte length, and a
	// short final record to exercise reads right up to the segment end.
	var metas []chunks.Meta
	for _, n := range []int{0, 5, 120, 1} {
		c := chunkenc.NewXORChunk()
		app, err := c.Appender()
		must(err)
		for i := range n {
			v := float64(i+1) / 7
			if n == 5 {
				v = []float64{math.Copysign(0, -1), 0, math.Inf(1), math.Inf(-1), math.Float64frombits(0x7ff0000000000002)}[i]
			}
			app.Append(0, int64(i)*1000-2000, v)
		}
		metas = append(metas, chunks.Meta{Chunk: c})
	}
	writer, err := chunks.NewWriter(dir)
	must(err)
	must(writer.WriteChunks(metas...))
	must(writer.Close())

	reader, err := chunks.NewDirReader(dir, nil)
	must(err)
	var records []record
	for _, meta := range metas {
		segment, offset := chunks.BlockChunkRef(meta.Ref).Unpack()
		if segment != 0 {
			panic("expected a single segment")
		}
		c, iterable, err := reader.ChunkOrIterable(meta)
		must(err)
		if iterable != nil {
			panic("expected an encoded chunk")
		}
		records = append(records, record{offset, byte(c.Encoding()), c.NumSamples(), hex.EncodeToString(c.Bytes())})
	}
	must(reader.Close())

	data, err := os.ReadFile(filepath.Join(dir, "000001"))
	must(err)
	expected, err := json.MarshalIndent(records, "", "  ")
	must(err)
	must(os.MkdirAll(out, 0o755))
	must(os.WriteFile(filepath.Join(out, "000001"), data, 0o644))
	must(os.WriteFile(filepath.Join(out, "expected.json"), append(expected, '\n'), 0o644))
}
