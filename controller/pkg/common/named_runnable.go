package common

type NamedRunnable interface {
	Runnable
	RunnableName() string
}
