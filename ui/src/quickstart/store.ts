import { useSyncExternalStore } from 'react';

import { isMockBackend } from '@/embed/embedMode';
import { emptyState, parseState, type QuickstartState, storageKey } from '@/quickstart/state';

// The in-browser demo keeps its progress apart from a real gateway's, for the session only.
const key = isMockBackend() ? `${storageKey}.embed` : storageKey;
const storage = () => (isMockBackend() ? sessionStorage : localStorage);

let current: QuickstartState = read();
const listeners = new Set<() => void>();

function read() {
	try {
		return parseState(storage().getItem(key));
	} catch {
		return emptyState();
	}
}

export function updateQuickstart(update: (state: QuickstartState) => QuickstartState) {
	current = update(current);
	try {
		storage().setItem(key, JSON.stringify(current));
	} catch {}
	for (const listener of listeners) listener();
}

export function resetQuickstart() {
	updateQuickstart(() => emptyState());
}

function subscribe(listener: () => void) {
	listeners.add(listener);
	const onStorage = (event: StorageEvent) => {
		if (event.key !== key) return;
		current = read();
		listener();
	};
	window.addEventListener('storage', onStorage);
	return () => {
		listeners.delete(listener);
		window.removeEventListener('storage', onStorage);
	};
}

export function useQuickstartState() {
	return useSyncExternalStore(subscribe, () => current);
}
