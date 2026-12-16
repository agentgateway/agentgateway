/** What the sidebar and the About tab show for the running build. */
export interface ProductVersion {
	/** The chip text: the release version, or the 7-char commit on a local build. */
	value: string;
	/** The chip's accessible name. */
	label: string;
	/** No release version is set, or the version marks a local build. */
	localBuild: boolean;
	/** The release version without a `v`; empty on a local build. */
	tag: string;
	/** The full commit of a local build; empty on a release. */
	commit: string;
	/** The GitHub release page for `tag`; empty on a local build or a `0.0.0-*` prerelease. */
	releaseNotesUrl: string;
	/** The line logged to the console when the UI loads. */
	logLine: string;
}

export const REPOSITORY = 'agentgateway/agentgateway';

const placeholders = new Set(['', 'dev', 'unknown']);
// `0.0.0` or `0.0.0-<sha>`, a git-describe `-g<sha>` suffix, a bare hash or `-dirty` mark a local build.
// Any other `0.0.0-*`, like a nightly's `0.0.0-alpha.g<sha>`, is published but has no release notes.
const placeholderVersion = /^0\.0\.0(-[0-9a-f]{7,40})?$/i;
const describeSuffix = /-g([0-9a-f]{7,40})$/i;
const bareHash = /^[0-9a-f]{7,64}$/i;
const unreleased = /^0\.0\.0-/;

// Defaults to empty, since an older gateway can leave a build field out.
function known(value = '') {
	const trimmed = value.trim().replace(/-dirty$/i, '');
	return placeholders.has(trimmed.toLowerCase()) ? '' : trimmed;
}

/** The version row for a build, or `null` when neither its version nor its commit is known. */
export function productVersion(version: string, commit: string): ProductVersion | null {
	const release = known(version).replace(/^v(?=\d)/i, '');
	const versionSha = describeSuffix.exec(release)?.[1] ?? (bareHash.test(release) ? release : '');
	const dirty = /-dirty$/i.test(version?.trim() ?? '');
	const looksLocal = dirty || placeholderVersion.test(release) || versionSha !== '';
	const hash = known(commit) || versionSha;

	// A release's tag already names its commit, so the commit is dropped.
	if (release && (!looksLocal || !hash)) {
		const tagged = !looksLocal && !unreleased.test(release);
		return {
			value: release,
			label: `Version ${release}`,
			localBuild: false,
			tag: release,
			commit: '',
			releaseNotesUrl: tagged ? `https://github.com/${REPOSITORY}/releases/tag/v${release}` : '',
			logLine: `Version ${release}`
		};
	}
	if (!hash) return null;
	const short = hash.slice(0, 7);
	return {
		value: short,
		label: `Version ${hash} (local build)`,
		localBuild: true,
		tag: '',
		commit: hash,
		releaseNotesUrl: '',
		logLine: `Version ${short} (local build), commit ${hash}`
	};
}
