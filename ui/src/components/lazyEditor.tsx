import { Button } from 'antd';
import { Component, type ComponentType, lazy, type ReactNode, Suspense } from 'react';

import { EditorLoading } from '@/components/EditorLoading';

export function lazyEditor<P extends object>(load: () => Promise<ComponentType<P>>) {
	const loadModule = () =>
		load().then(
			Editor => ({ default: Editor }),
			(error: unknown) => {
				// Let editors mounted later try the import again.
				Editor = lazy(loadModule);
				throw error;
			}
		);
	let Editor = lazy(loadModule);
	return function LazyEditor(props: P) {
		return (
			<LazyEditorBoundary>
				<Editor {...props} />
			</LazyEditorBoundary>
		);
	};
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
