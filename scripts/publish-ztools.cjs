const fs = require('fs');
const os = require('os');
const path = require('path');
const { execSync } = require('child_process');
const { assertReleaseVersion, extractReleaseNotes } = require('./release-utils.cjs');

const rootDir = path.resolve(__dirname, '..');
const ztoolsPublishRepoDir = path.join(rootDir, '.ztools-publish-repo');

function run(cmd, opts = {}) {
    console.log(`  > ${cmd}`);
    execSync(cmd, { stdio: 'inherit', cwd: rootDir, ...opts });
}

function ensureCleanDir(dir) {
    if (fs.existsSync(dir)) {
        fs.rmSync(dir, { recursive: true, force: true });
    }
    fs.mkdirSync(dir, { recursive: true });
}

function copyRecursive(src, dst) {
    const stat = fs.statSync(src);
    if (stat.isDirectory()) {
        fs.mkdirSync(dst, { recursive: true });
        for (const entry of fs.readdirSync(src)) {
            copyRecursive(path.join(src, entry), path.join(dst, entry));
        }
        return;
    }
    fs.mkdirSync(path.dirname(dst), { recursive: true });
    fs.copyFileSync(src, dst);
}

function writeJson(filePath, value, indent = 2) {
    fs.writeFileSync(filePath, JSON.stringify(value, null, indent) + '\n');
}

function normalizeChangelogForCommit(changelog) {
    return changelog
        .replace(/^##\s+/gm, '')
        .replace(/\*\*/g, '')
        .trim();
}

/**
 * plugin-cli 校验的版本标题只接受「## 1.10.4 - YYYY-MM-DD」，
 * 且在首个 ### 子标题前必须有至少一行非空正文，否则会被判定为缺少有效更新日志。
 */
function normalizeReleaseHeading(section, version) {
    const normalized = section.replace(/^##\s+v(?=\d)/i, '## ');
    const lines = normalized.split(/\r?\n/);
    const firstNonEmptyAfterHeading = lines.slice(1).findIndex(line => line.trim().length > 0);
    if (firstNonEmptyAfterHeading >= 0 && /^#{1,6}\s+/.test(lines[firstNonEmptyAfterHeading + 1])) {
        lines.splice(1, 0, '', `项目管理器 v${version} 版本更新。`);
    }
    return lines.join('\n');
}

const isDryRun = process.argv.includes('--dry-run');
if (isDryRun) console.log('\n🧪 DRY RUN MODE — will not actually publish\n');

const version = assertReleaseVersion(JSON.parse(fs.readFileSync(path.join(rootDir, 'package.json'), 'utf8')).version);
const changelogSource = fs.readFileSync(path.join(rootDir, 'CHANGELOG.md'), 'utf8');
const changelogContent = extractReleaseNotes(changelogSource, version);
if (!changelogContent) {
    console.error(`❌ CHANGELOG.md 中找不到 v${version} 的发布说明。`);
    process.exit(1);
}
const commitMessage = [
    `chore(release): ztools source v${version}`,
    '',
    '更新日志',
    '',
    normalizeChangelogForCommit(changelogContent),
    ''
].join('\n');

console.log(`\n Publishing ZTools plugin (v${version})...\n`);

if (isDryRun) {
    console.log('\n🧪 Dry run: source, version, and release notes validated.');
    console.log('   Skipping publish workspace creation and plugin-cli publish.\n');
    process.exit(0);
}

try {
    ensureCleanDir(ztoolsPublishRepoDir);

    // Source code & build config
    copyRecursive(path.join(rootDir, 'src'), path.join(ztoolsPublishRepoDir, 'src'));
    copyRecursive(path.join(rootDir, 'public'), path.join(ztoolsPublishRepoDir, 'public'));
    for (const file of ['index.html', 'vite.config.ts', 'uno.config.ts', 'tsconfig.json', 'tsconfig.node.json']) {
        copyRecursive(path.join(rootDir, file), path.join(ztoolsPublishRepoDir, file));
    }

    // ZTools plugin files → repo root (NOT as ztools/ subdirectory)
    copyRecursive(path.join(rootDir, 'ztools', 'plugin.json'), path.join(ztoolsPublishRepoDir, 'plugin.json'));
    copyRecursive(path.join(rootDir, 'ztools', 'preload.js'), path.join(ztoolsPublishRepoDir, 'preload.js'));
    copyRecursive(path.join(rootDir, 'public', 'logo.png'), path.join(ztoolsPublishRepoDir, 'logo.png'));
    copyRecursive(path.join(rootDir, 'README.md'), path.join(ztoolsPublishRepoDir, 'README.md'));
    copyRecursive(path.join(rootDir, 'docs', 'images'), path.join(ztoolsPublishRepoDir, 'docs', 'images'));
    // CI custom build script at root (normalize to LF for Linux runners)
    const buildScript = fs.readFileSync(path.join(rootDir, 'ztools', 'build-plugin.sh'), 'utf8').replace(/\r\n/g, '\n');
    fs.writeFileSync(path.join(ztoolsPublishRepoDir, 'build-plugin.sh'), buildScript, 'utf8');

    // package.json (keep build scripts for CI)
    const publishPackageJson = {
        ...JSON.parse(fs.readFileSync(path.join(rootDir, 'package.json'), 'utf8')),
        private: true,
    };
    writeJson(path.join(ztoolsPublishRepoDir, 'package.json'), publishPackageJson, 2);

    // Sync version in plugin.json
    const publishPluginJsonPath = path.join(ztoolsPublishRepoDir, 'plugin.json');
    const publishPluginJson = JSON.parse(fs.readFileSync(publishPluginJsonPath, 'utf8'));
    publishPluginJson.version = version;
    writeJson(publishPluginJsonPath, publishPluginJson, 4);

    fs.writeFileSync(
        path.join(ztoolsPublishRepoDir, 'CHANGELOG.md'),
        `# 更新日志\n\n${normalizeReleaseHeading(changelogContent.trim(), version)}\n`,
        'utf8'
    );

    run('git init', { cwd: ztoolsPublishRepoDir });
    const commitMsgPath = path.join(os.tmpdir(), `ztools-commit-msg-${process.pid}-${Date.now()}.txt`);
    fs.writeFileSync(commitMsgPath, commitMessage, 'utf8');
    try {
        run('git add .', { cwd: ztoolsPublishRepoDir });
        run(`git commit -F "${commitMsgPath}"`, { cwd: ztoolsPublishRepoDir });
    } finally {
        fs.rmSync(commitMsgPath, { force: true });
    }

    // plugin-cli reads plugin.json from cwd; plugin.json is at repo root
    run('npx @ztools-center/plugin-cli@latest publish', { cwd: ztoolsPublishRepoDir });
    console.log(`\n✅ ZTools plugin v${version} published successfully\n`);
} catch (e) {
    console.error('❌ ZTools publish failed:', e.message);
    console.log('💡 You can retry manually:');
    console.log(`   cd .ztools-publish-repo && npx @ztools-center/plugin-cli@latest publish`);
    process.exit(1);
}
