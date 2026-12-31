package common

import (
	"context"
	"net/http"

	"k8s.io/apimachinery/pkg/runtime"
)

// Manager is the part of controller startup exposed to extensions.
type Manager interface {
	Add(Runnable) error
	AddReadyzCheck(string, func(*http.Request) error) error
	GetScheme() *runtime.Scheme
}

type Runnable interface {
	Start(context.Context) error
}

// Runnables default to leader-only. Return false to run on every replica.
type LeaderElectionRunnable interface {
	Runnable
	NeedLeaderElection() bool
}
