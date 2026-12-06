package krtxds

// PushesInProgress returns the number of pushes holding a push slot.
func PushesInProgress(s *DiscoveryServer) int {
	s.pushQueue.cond.L.Lock()
	defer s.pushQueue.cond.L.Unlock()
	return len(s.pushQueue.processing)
}
