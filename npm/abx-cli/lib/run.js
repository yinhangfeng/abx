'use strict';

const { spawnSync } = require('node:child_process');
const path = require('node:path');
const fs = require('node:fs');

const PLATFORMS = {
  'darwin-arm64': 'abx-cli-darwin-arm64',
  'darwin-x64': 'abx-cli-darwin-x64',
  'linux-arm64': 'abx-cli-linux-arm64',
  'linux-x64': 'abx-cli-linux-x64',
};

module.exports = function run(binaryName) {
  const key = `${process.platform}-${process.arch}`;
  const pkg = PLATFORMS[key];
  const args = process.argv.slice(2);
  if (!pkg) {
    console.error(
      `abx: 不支持的平台 ${process.platform}-${process.arch}。` +
        '可用平台：linux-x64 / linux-arm64 / darwin-x64 / darwin-arm64。',
    );
    process.exit(1);
  }
  let pkgDir;
  try {
    pkgDir = path.dirname(require.resolve(`${pkg}/package.json`));
  } catch (error) {
    console.error(
      `abx: 未找到平台包 ${pkg}（请重新安装 abx-cli，确保 optionalDependencies 已安装）。\n${error.message}`,
    );
    process.exit(1);
  }
  const binPath = path.join(pkgDir, 'bin', binaryName);
  if (!fs.existsSync(binPath)) {
    console.error(`abx: 平台包 ${pkg} 中缺少可执行文件 ${binPath}`);
    process.exit(1);
  }
  const result = spawnSync(binPath, args, { stdio: 'inherit' });
  if (result.error) {
    console.error(`abx: 无法启动 ${binaryName}: ${result.error.message}`);
    process.exit(1);
  }
  if (result.signal) {
    process.kill(process.pid, result.signal);
    return;
  }
  process.exit(result.status === null ? 1 : result.status);
};
