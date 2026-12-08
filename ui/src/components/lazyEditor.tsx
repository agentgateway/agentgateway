import { Button } from 'antd';
import { Component, type ComponentType, lazy, type ReactNode, Suspense, useState } from 'react';

import { EditorLoading } from '@/components/EditorLoading';

export function lazyEditor<P extends object>(load: () => Promise<ComponentType<P>>) {
	let loadFailed = false;
	const loadModule = () =>
		load().then(
			Editor => ({ default: Editor }),
			(error: unknown) => {
				loadFailed = true;
				throw error;
			}
		);
	let Editor = lazy(loadModule);
	return function LazyEditor(props: P) {
		const [attempt, setAttempt] = useState(0);
		function retry() {
			if (loadFailed) {
				loadFailed = false;
				Editor = lazy(loadModule);
			}
			setAttempt(current => current + 1);
		}
		return (
			<LazyEditorBoundary key={attempt} onRetry={retry}>
				<Editor {...props} />
			</LazyEditorBoundary>
		);
	};
}

type LazyEditorBoundaryProps = {
	children: ReactNode;
	onRetry: () => void;
};

class LazyEditorBoundary extends Component<LazyEditorBoundaryProps, { failed: boolean }> {
	state = { failed: false };

	static getDerivedStateFromError() {
		return { failed: true };
	}

	render() {
		if (this.state.failed) {
			return (
				<div className="editor-loading editor-load-error" role="alert">
					<span>The editor couldn't be displayed.</span>
					<Button size="small" onClick={this.props.onRetry}>
						Retry
					</Button>
					<Button size="small" type="link" onClick={() => window.location.reload()}>
						Reload page
					</Button>
				</div>
			);
		}
		return <Suspense fallback={<EditorLoading />}>{this.props.children}</Suspense>;
	}
}
