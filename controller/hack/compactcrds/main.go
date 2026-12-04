// Command compactcrds rewrites every YAML file in a directory as single-line JSON.
//
// A Helm release Secret holds the chart's files alongside the rendered manifest and is capped at 1MiB,
// so the packaged CRD chart stores its CRDs in the most compact form Helm can still parse.
package main

import (
	"log"
	"os"
	"path/filepath"

	"sigs.k8s.io/yaml"
)

func main() {
	if len(os.Args) != 2 {
		log.Fatal("usage: compactcrds <dir>")
	}
	files, err := filepath.Glob(filepath.Join(os.Args[1], "*.yaml"))
	if err != nil {
		log.Fatal(err)
	}
	for _, file := range files {
		in, err := os.ReadFile(file) //nolint:gosec // G703: the path is supplied by the build
		if err != nil {
			log.Fatal(err)
		}
		out, err := yaml.YAMLToJSON(in)
		if err != nil {
			log.Fatal(err)
		}
		if err := os.WriteFile(file, out, 0o644); err != nil { //nolint:gosec // G306: chart files are world readable
			log.Fatal(err)
		}
	}
}
