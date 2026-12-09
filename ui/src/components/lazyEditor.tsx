import { Button } from 'antd';
import { Component, type ComponentType, lazy, type ReactNode, Suspense } from 'react';

import { EditorLoading } from '@/components/EditorLoading';

const preloaders: Array<() => Promise<unknown>> = [];
let preloadRequested = false;

export function lazyEditor<P extends object>(load: () => Promise<ComponentType<P>>) {
	let pending: Promise<{ default: ComponentType<P> }> | undefined;
	const loadModule = () => {
		pending ??= load().then(
			component => ({ default: component }),
			(error: unknown) => {
				// Let editors mounted later try the import again.
				pending = undefined;
				Editor = lazy(loadModule);
				throw error;
			}
		);
		return pending;
	};
	let Editor = lazy(loadModule);
	registerPreload(loadModule);
	return function LazyEditor(props: P) {
		return (
			<LazyEditorBoundary>
				<Editor {...props} />
			</LazyEditorBoundary>
		);
	};
}

export function registerPreload(load: () => Promise<unknown>) {
	preloaders.push(load);
	// Modules registered by lazy routes after preloadEditors() ran still get preloaded.
	if (preloadRequested) whenIdle(() => load().catch(() => {}));
}

// Start fetching editor chunks once the browser is idle so opening one doesn't wait on the network.
export function preloadEditors() {
	return whenIdle(() => {
		preloadRequested = true;
		for (const preload of preloaders) preload().catch(() => {});
	});
}

function whenIdle(run: () => void) {
	if ('requestIdleCallback' in window) {
		const id = window.requestIdleCallback(run, { timeout: 2_000 });
		return () => window.cancelIdleCallback(id);
	}
	const id = setTimeout(run, 1_000);
	return () => clearTimeout(id);
}

class LazyEditorBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
	state = { failed: false };

	static getDerivedStateFromError() {
		return { failed: true };
	}

	render() {
		if (this.state.failed) {
			return (
				<div className="editor-loading editor-load-error" role="alert">
					<span>The editor couldn't be displayed.</span>
					<Button size="small" onClick={() => window.location.reload()}>
						Reload page
					</Button>
				</div>
			);
		}
		return <Suspense fallback={<EditorLoading />}>{this.props.children}</Suspense>;
	}
}
