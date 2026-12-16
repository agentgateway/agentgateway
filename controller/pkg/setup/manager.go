package setup

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"sync"
	"time"

	"github.com/prometheus/client_golang/prometheus/promhttp"
	"golang.org/x/sync/errgroup"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/client-go/rest"

	"github.com/agentgateway/agentgateway/controller/pkg/common"
	"github.com/agentgateway/agentgateway/controller/pkg/metrics"
)

// ManagerOptions configures the controller's workers and HTTP endpoints.
type ManagerOptions struct {
	Scheme                  *runtime.Scheme
	HealthProbeBindAddress  string
	MetricsBindAddress      string
	LeaderElection          bool
	LeaderElectionNamespace string
	LeaderElectionID        string
}

type manager struct {
	config *rest.Config
	opts   ManagerOptions

	mu      sync.Mutex
	started bool
	workers []common.Runnable
	ready   map[string]func(*http.Request) error
}

func newManager(config *rest.Config, opts ManagerOptions) (*manager, error) {
	if opts.Scheme == nil {
		return nil, errors.New("manager requires a scheme")
	}
	if opts.LeaderElection && (config == nil || opts.LeaderElectionNamespace == "" || opts.LeaderElectionID == "") {
		return nil, errors.New("leader election requires a Kubernetes config, namespace and ID")
	}
	return &manager{config: config, opts: opts, ready: make(map[string]func(*http.Request) error)}, nil
}

func (m *manager) GetScheme() *runtime.Scheme {
	return m.opts.Scheme
}

func (m *manager) Add(r common.Runnable) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.started {
		return errors.New("cannot add a worker after manager startup")
	}
	m.workers = append(m.workers, r)
	return nil
}

func (m *manager) AddReadyzCheck(name string, check func(*http.Request) error) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.started {
		return errors.New("cannot add a readiness check after manager startup")
	}
	if _, ok := m.ready[name]; ok {
		return fmt.Errorf("readiness check %q already registered", name)
	}
	m.ready[name] = check
	return nil
}

func (m *manager) Start(ctx context.Context) error {
	m.mu.Lock()
	if m.started {
		m.mu.Unlock()
		return errors.New("manager already started")
	}
	m.started = true
	m.mu.Unlock()

	group, ctx := errgroup.WithContext(ctx)
	if addr := m.opts.HealthProbeBindAddress; addr != "" && addr != "0" {
		mux := http.NewServeMux()
		mux.HandleFunc("/healthz", func(w http.ResponseWriter, _ *http.Request) {
			_, _ = w.Write([]byte("ok"))
		})
		mux.HandleFunc("/readyz", func(w http.ResponseWriter, r *http.Request) {
			for name, check := range m.ready {
				if err := check(r); err != nil {
					slog.Debug("readiness check failed", "check", name, "error", err)
					http.Error(w, name+" failed", http.StatusInternalServerError)
					return
				}
			}
			_, _ = w.Write([]byte("ok"))
		})
		group.Go(func() error { return serve(ctx, addr, mux) })
	}
	if addr := m.opts.MetricsBindAddress; addr != "" && addr != "0" {
		mux := http.NewServeMux()
		mux.Handle("/metrics", promhttp.HandlerFor(metrics.Registry(), promhttp.HandlerOpts{}))
		group.Go(func() error { return serve(ctx, addr, mux) })
	}

	elected := make(chan struct{})
	for _, worker := range m.workers {
		group.Go(func() error {
			if r, ok := worker.(common.LeaderElectionRunnable); !ok || r.NeedLeaderElection() {
				select {
				case <-ctx.Done():
					return nil
				case <-elected:
				}
			}
			if ctx.Err() != nil {
				return nil
			}
			return worker.Start(ctx)
		})
	}
	if m.opts.LeaderElection {
		group.Go(func() error { return m.runElection(ctx, elected) })
	} else {
		close(elected)
	}

	done := make(chan error, 1)
	go func() { done <- group.Wait() }()

	// Wait also cancels the group context when every worker exits successfully.
	<-ctx.Done()
	if errors.Is(context.Cause(ctx), errLeaderElectionLost) {
		// A former leader must exit even if a worker is stuck.
		return errLeaderElectionLost
	}
	const shutdownTimeout = 30 * time.Second
	select {
	case err := <-done:
		return err
	case <-time.After(shutdownTimeout):
		return fmt.Errorf("workers failed to stop within %s: %w", shutdownTimeout, context.Cause(ctx))
	}
}

func serve(ctx context.Context, address string, handler http.Handler) error {
	srv := &http.Server{Addr: address, Handler: handler, ReadHeaderTimeout: 10 * time.Second}
	stop := context.AfterFunc(ctx, func() { _ = srv.Close() })
	defer stop()
	if err := srv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		return fmt.Errorf("serving %s: %w", address, err)
	}
	return nil
}
