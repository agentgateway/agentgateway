package catalog

import (
	"os"
	"reflect"
	"strings"
	"testing"

	"istio.io/istio/pilot/test/util"
)

func TestOpenAIPricing(t *testing.T) {
	// Relevant sections from OpenAI's markdown pricing page.
	f, err := os.Open("testdata/openai-pricing.md")
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	cat, _, err := openaiParsePricing(f)
	if err != nil {
		t.Fatal(err)
	}
	if err := cat.Validate(); err != nil {
		t.Fatal(err)
	}
	got, err := marshalCatalog(cat, true)
	if err != nil {
		t.Fatal(err)
	}
	util.CompareContent(t, got, "testdata/openai-pricing.golden.json")
}

func TestOpenAIMinuteEstimates(t *testing.T) {
	const pricing = `GPT-Realtime
| Model | Modality | Input | Output |
| --- | --- | --- | --- |
| realtime | Audio | $10 | $20 |

Speech and transcription
| Model | Details | Estimated cost | Input | Output |
| --- | --- | --- | --- | --- |
| gpt-4o-transcribe | Transcription | $0.006 / minute | $2.50 | $10.00 |
| realtime | Live transcription | $0.017 / minute | - | - |
| audio | Audio | $0.02 / minute | - | $12.00 |
| split | Transcription | $0.01 / minute | - | - |
| split | Text | - | $0.50 | - |
| Whisper | Transcription | $0.006 / minute | - | - |`
	cat, _, err := openaiParsePricing(strings.NewReader(pricing))
	if err != nil {
		t.Fatal(err)
	}
	models := cat.Providers[openaiProviderID].Models
	for id, want := range map[string]Rates{
		"gpt-4o-transcribe": {Input: "2.5", Output: "10"},
		"realtime":          {InputAudio: "10", OutputAudio: "20"},
		"audio":             {OutputAudio: "12"},
		"split":             {Input: "0.5"},
		"whisper-1":         {PerAudioMinute: "0.006"},
	} {
		if got := models[id].Rates; !reflect.DeepEqual(got, want) {
			t.Errorf("%s rates = %+v, want %+v", id, got, want)
		}
	}
}
