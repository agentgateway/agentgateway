import { Button } from 'antd';
import {
	BarChart3,
	Bolt,
	BookOpen,
	Bot,
	Boxes,
	Braces,
	Cable,
	Coins,
	FileCode2,
	Home,
	KeyRound,
	type LucideIcon,
	Network,
	Play,
	Route,
	ScrollText,
	Server,
	Shield,
	ShieldCheck,
	SlidersHorizontal
} from 'lucide-react';

import { baseDestinations, type Destination, type DestinationKey, docsBase } from '@/assistant';
import { ButtonLink } from '@/components/Primitives';

/** The sidebar's icons, by name. Page links and the assistant use them so a page keeps one icon. */
export const pageIcons: Record<string, LucideIcon> = {
	BarChart3,
	Bolt,
	Bot,
	Boxes,
	Braces,
	Cable,
	Coins,
	FileCode2,
	Home,
	KeyRound,
	Network,
	Play,
	Route,
	ScrollText,
	Server,
	Shield,
	ShieldCheck,
	SlidersHorizontal
};

export const destinations = baseDestinations;

export type NextStep = DestinationKey;

/** Links to the pages that usually come next, shown after a save. */
export function NextSteps(props: {
	steps: Array<NextStep | Destination>;
	docs?: string;
	/** Replaces the docs base. */
	docsHref?: string;
	docsLabel?: string;
	/** Null drops the leading label. */
	label?: string | null;
	extra?: React.ReactNode;
}) {
	const label = props.label === undefined ? 'Next:' : props.label;
	const docsHref = props.docsHref ?? (props.docs ? `${docsBase}${props.docs}` : null);
	return (
		<div className="next-steps">
			{label ? <span>{label}</span> : null}
			{props.steps.map(step => {
				const dest: Destination = typeof step === 'string' ? destinations[step] : step;
				const Icon = pageIcons[dest.icon] ?? BookOpen;
				return (
					<ButtonLink
						key={`${dest.to}?${new URLSearchParams(dest.search)}#${dest.hash ?? ''}`}
						size="small"
						icon={<Icon size={14} />}
						to={dest.to}
						hash={dest.hash}
						search={dest.search}
					>
						{dest.label}
					</ButtonLink>
				);
			})}
			{props.extra}
			{docsHref ? (
				<Button
					size="small"
					type="link"
					icon={<BookOpen size={14} />}
					href={docsHref}
					target="_blank"
					rel="noreferrer"
				>
					{props.docsLabel ?? 'Docs'}
				</Button>
			) : null}
		</div>
	);
}
