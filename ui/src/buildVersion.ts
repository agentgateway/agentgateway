const commitHash = /^([0-9a-f]{40}|[0-9a-f]{64})(-dirty)?$/i;

/** Short sidebar label for a build: the release version, or a 7-char commit when the build has none. */
export function buildVersionLabel(version: string): string {
	const match = commitHash.exec(version.trim());
	if (!match) return version.trim();
	return `${match[1].slice(0, 7)}${match[2] ?? ''}`;
}
