import { Button } from 'antd';
import { ExternalLink } from 'lucide-react';
import type { ReactNode } from 'react';

import { CopyButton } from '@/components/CopyButton';
import { PageHeader } from '@/components/Primitives';
import { useRuntimeInfo } from '@/hooks';
import { productVersion, REPOSITORY } from '@/productVersion';

function Row(props: { label: string; children: ReactNode; copy?: ReactNode }) {
	return (
		<div className="about-row">
			<span className="about-row-label">{props.label}</span>
			<span className="about-row-value">{props.children}</span>
			{props.copy}
		</div>
	);
}

export function AboutSettingsPage() {
	const runtime = useRuntimeInfo();
	const build = runtime.data?.build;
	const version = build ? productVersion(build.version, build.gitRevision) : null;

	return (
		<div className="page-stack">
			<PageHeader
				title="About"
				description="Check the version and build details of this gateway."
			/>
			{runtime.isPending ? null : !build || !version ? (
				<p className="muted-copy">Version unknown.</p>
			) : (
				<div className="about">
					<p className="about-caption">Version Information</p>
					<div className="about-card">
						{version.tag ? (
							<Row label="Version" copy={<CopyButton value={version.tag} label="Copy version" />}>
								{version.tag}
							</Row>
						) : (
							<Row label="Commit" copy={<CopyButton value={version.commit} label="Copy commit" />}>
								<code>{version.commit}</code>
							</Row>
						)}
						{build.buildProfile && build.buildTarget ? (
							<Row label="Build">{`${build.buildProfile}, ${build.buildTarget}`}</Row>
						) : null}
						{build.rustVersion ? <Row label="Rust">{build.rustVersion}</Row> : null}
						<Row label="Repository">
							<Button
								type="link"
								className="inline-link-button"
								href={`https://github.com/${REPOSITORY}`}
								target="_blank"
								rel="noreferrer"
								icon={<ExternalLink size={13} />}
								iconPlacement="end"
							>
								{REPOSITORY}
							</Button>
						</Row>
					</div>
					{version.releaseNotesUrl ? (
						<Button
							className="about-release-notes"
							href={version.releaseNotesUrl}
							target="_blank"
							rel="noreferrer"
							icon={<ExternalLink size={16} />}
							iconPlacement="end"
						>
							View release notes
						</Button>
					) : null}
				</div>
			)}
		</div>
	);
}
