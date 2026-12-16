package nack

import (
	"testing"

	"go.uber.org/goleak"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient/fake"
)

func TestMain(m *testing.M) {
	goleak.VerifyTestMain(m)
}

func TestPublisherShutdownStopsEventBroadcaster(t *testing.T) {
	fakeClient := fake.NewClient(t)
	stop := make(chan struct{})
	fakeClient.RunAndWait(stop)
	publisher := NewPublisher(fakeClient)

	publisher.Shutdown()
	close(stop)

	goleak.VerifyNone(t)
}
