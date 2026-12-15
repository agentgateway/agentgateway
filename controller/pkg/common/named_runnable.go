package common

import "context"

type NamedRunnable interface {
	Start(context.Context) error
	RunnableName() string
}
