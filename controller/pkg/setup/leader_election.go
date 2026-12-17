package setup

import (
	"context"
	"errors"
	"os"
	"time"

	corev1 "k8s.io/api/core/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/util/uuid"
	coordinationv1 "k8s.io/client-go/kubernetes/typed/coordination/v1"
	typedcorev1 "k8s.io/client-go/kubernetes/typed/core/v1"
	"k8s.io/client-go/rest"
	"k8s.io/client-go/tools/leaderelection"
	"k8s.io/client-go/tools/leaderelection/resourcelock"
	"k8s.io/client-go/tools/record"
)

var errLeaderElectionLost = errors.New("leader election lost")

func (m *manager) runElection(ctx context.Context, elected chan<- struct{}) error {
	const renewDeadline = 10 * time.Second
	hostname, err := os.Hostname()
	if err != nil {
		return err
	}
	id := hostname + "_" + string(uuid.NewUUID())
	cfg := rest.AddUserAgent(rest.CopyConfig(m.config), "leader-election")
	cfg.Timeout = renewDeadline / 2
	leases, err := coordinationv1.NewForConfig(cfg)
	if err != nil {
		return err
	}
	core, err := typedcorev1.NewForConfig(cfg)
	if err != nil {
		return err
	}
	events := record.NewBroadcaster()
	defer events.Shutdown()
	events.StartRecordingToSink(&typedcorev1.EventSinkImpl{Interface: core.Events("")})
	lock := &resourcelock.LeaseLock{
		LeaseMeta: metav1.ObjectMeta{Name: m.opts.LeaderElectionID, Namespace: m.opts.LeaderElectionNamespace},
		Client:    leases,
		LockConfig: resourcelock.ResourceLockConfig{
			Identity:      id,
			EventRecorder: events.NewRecorder(m.opts.Scheme, corev1.EventSource{Component: id}),
		},
	}
	elector, err := leaderelection.NewLeaderElector(leaderelection.LeaderElectionConfig{
		Lock:          lock,
		Name:          m.opts.LeaderElectionID,
		LeaseDuration: 15 * time.Second,
		RenewDeadline: renewDeadline,
		RetryPeriod:   2 * time.Second,
		Callbacks: leaderelection.LeaderCallbacks{
			OnStartedLeading: func(context.Context) { close(elected) },
			OnStoppedLeading: func() {},
		},
	})
	if err != nil {
		return err
	}
	elector.Run(ctx)
	if ctx.Err() == nil {
		return errLeaderElectionLost
	}
	return nil
}
