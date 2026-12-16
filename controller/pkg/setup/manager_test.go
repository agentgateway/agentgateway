package setup

import (
	"context"
	"errors"
	"net/http"
	"testing"
	"testing/synctest"
	"time"

	"github.com/stretchr/testify/require"
	"k8s.io/client-go/kubernetes/scheme"
	"k8s.io/client-go/rest"
	"k8s.io/client-go/rest/fake"
)

type testWorker func(context.Context) error

func (w testWorker) Start(ctx context.Context) error { return w(ctx) }

type replicaWorker struct{ testWorker }

func (replicaWorker) NeedLeaderElection() bool { return false }

func TestManagerElection(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		// Hold the first lease read, allow creation, then fail all renewals.
		grant := make(chan struct{})
		var readLease bool
		client := fake.CreateHTTPClient(func(r *http.Request) (*http.Response, error) {
			switch r.Method {
			case http.MethodGet:
				if readLease {
					return nil, errors.New("lease unavailable")
				}
				readLease = true
				<-grant
				return &http.Response{StatusCode: http.StatusNotFound, Body: http.NoBody}, nil
			case http.MethodPost:
				return &http.Response{
					StatusCode: http.StatusCreated,
					Header:     http.Header{"Content-Type": {"application/json"}},
					Body:       r.Body,
				}, nil
			default:
				return nil, errors.New("lease renewal failed")
			}
		})
		m, err := newManager(&rest.Config{
			Host:        "https://kubernetes.test",
			Transport:   client.Transport,
			ContentType: "application/json",
		}, ManagerOptions{
			Scheme:                  scheme.Scheme,
			LeaderElection:          true,
			LeaderElectionNamespace: "ns",
			LeaderElectionID:        "test",
		})
		require.NoError(t, err)

		var replicaStarted, leaderStarted bool
		release := make(chan struct{})
		defer close(release)
		require.NoError(t, m.Add(replicaWorker{func(ctx context.Context) error {
			replicaStarted = true
			<-ctx.Done()
			return nil
		}}))
		require.NoError(t, m.Add(testWorker(func(context.Context) error {
			leaderStarted = true
			<-release // Ignore cancellation to verify lease loss skips graceful shutdown.
			return nil
		})))

		result := make(chan error, 1)
		go func() { result <- m.Start(t.Context()) }()
		synctest.Wait()
		require.True(t, replicaStarted)
		require.False(t, leaderStarted)
		close(grant)
		synctest.Wait()
		require.True(t, leaderStarted)
		select {
		case err := <-result:
			require.ErrorIs(t, err, errLeaderElectionLost)
		case <-time.After(15 * time.Second):
			t.Fatal("manager waited for stuck worker after lease loss")
		}
	})
}

func TestManagerShutdown(t *testing.T) {
	for _, tc := range []struct {
		name string
		err  error
	}{
		{"parent cancellation", nil},
		{"worker failure", errors.New("worker failed")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				ctx, cancel := context.WithCancel(t.Context())
				defer cancel()
				m, err := newManager(nil, ManagerOptions{Scheme: scheme.Scheme})
				require.NoError(t, err)
				started := make(chan struct{})
				stopped := make(chan struct{})
				require.NoError(t, m.Add(testWorker(func(ctx context.Context) error {
					close(started)
					<-ctx.Done()
					time.Sleep(time.Second)
					close(stopped)
					return nil
				})))
				require.NoError(t, m.Add(testWorker(func(context.Context) error {
					<-started
					if tc.err == nil {
						cancel()
					}
					return tc.err
				})))
				require.ErrorIs(t, m.Start(ctx), tc.err)
				select {
				case <-stopped:
				default:
					t.Fatal("manager returned before worker stopped")
				}
			})
		})
	}
}
