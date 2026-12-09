import { Navigate, Outlet, useRouterState } from '@tanstack/react-router';
import { useEffect, useRef } from 'react';

/** The Quickstart alone, for an iframe: no sidebar or header, and its height posted to the parent. */
export function QuickstartOnlyShell() {
	const pathname = useRouterState({ select: state => state.location.pathname });
	const ref = useRef<HTMLDivElement>(null);

	useEffect(() => {
		const element = ref.current;
		if (!element || window.parent === window) return;
		const observer = new ResizeObserver(() => {
			window.parent.postMessage(
				{ type: 'agw-qs-height', height: Math.ceil(element.getBoundingClientRect().height) },
				'*'
			);
		});
		observer.observe(element);
		return () => observer.disconnect();
	}, []);

	return (
		<div ref={ref} className="content">
			{pathname.startsWith('/quickstart') ? <Outlet /> : <Navigate to="/quickstart" replace />}
		</div>
	);
}
