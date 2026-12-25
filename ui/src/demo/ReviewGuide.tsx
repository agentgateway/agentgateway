import type { RegisteredRouter } from '@tanstack/react-router';
import { Check, Compass, ListChecks, ScanEye } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import '@/demo/reviewGuide.css';

type Guide = {
	title: string;
	intro?: string;
	stops: { title: string; path: string; hint: string }[];
};

export function ReviewGuide({ guide, router }: { guide: Guide; router: RegisteredRouter }) {
	const tabs = [{ title: 'Explore', path: '/', hint: guide.intro }, ...guide.stops];
	const [active, setActive] = useState(0);
	const [visited, setVisited] = useState<Set<string>>(new Set());
	const bar = useRef<HTMLElement>(null);

	useLayoutEffect(() => {
		const header = bar.current;
		if (!header) return;
		const root = document.documentElement;
		function measure() {
			bar.current
				?.querySelector('nav [aria-current]')
				?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
			root.style.setProperty('--review-height', `${bar.current?.offsetHeight}px`);
		}
		measure();
		const observer = new ResizeObserver(measure);
		observer.observe(header);
		return () => {
			observer.disconnect();
			root.style.removeProperty('--review-height');
		};
	}, []);

	useEffect(() => {
		// Keep the hint when the drawer closes. Reset to free exploration on other pages.
		function sync() {
			const path = window.location.hash.slice(1) || '/';
			const index = guide.stops.findIndex(stop => stop.path === path);
			if (index >= 0) {
				setActive(index + 1);
				setVisited(previous => new Set(previous).add(path));
			} else
				setActive(previous =>
					guide.stops[previous - 1]?.path.split(/[?#]/)[0] === path.split(/[?#]/)[0] ? previous : 0
				);
		}
		sync();
		const unsubscribe = router.subscribe('onResolved', sync);
		window.addEventListener('hashchange', sync);
		return () => {
			unsubscribe();
			window.removeEventListener('hashchange', sync);
		};
	}, [guide, router]);
	useEffect(() => {
		bar.current
			?.querySelectorAll('nav a')
			[active]?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
	}, [active]);

	return (
		<header className="pr-review" ref={bar}>
			<div className="pr-review-row">
				<div className="pr-review-title">
					<ListChecks size={18} aria-hidden />
					<span>{guide.title}</span>
				</div>
				<nav aria-label={guide.title}>
					{tabs.map(({ title, path }, i) => (
						<a
							href={`#${path}`}
							key={path}
							aria-current={i === active ? 'page' : undefined}
							onClick={event => {
								event.preventDefault();
								window.location.hash = path;
							}}
						>
							{i === 0 ? (
								<Compass size={16} aria-hidden />
							) : (
								<span className="pr-review-index" aria-hidden>
									{visited.has(path) && i !== active ? <Check size={13} /> : i}
								</span>
							)}
							{title}
						</a>
					))}
				</nav>
				<span
					className="pr-review-count"
					title={`${visited.size} of ${guide.stops.length} visited`}
				>
					{visited.size} / {guide.stops.length}
				</span>
			</div>
			{tabs[active].hint && (
				<div className="pr-review-hint" aria-live="polite">
					<ScanEye size={16} aria-hidden />
					<span>{tabs[active].hint}</span>
				</div>
			)}
		</header>
	);
}
