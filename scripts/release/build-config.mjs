// Adapted from Sonux's release configuration generator.
import fs from 'node:fs';
const pkg = JSON.parse(fs.readFileSync('package.json'));
const version = process.env.VERSION ?? pkg.version;
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error('Invalid release version');
const config = JSON.parse(fs.readFileSync('src-tauri/tauri.conf.json'));
const cargo = fs.readFileSync('src-tauri/Cargo.toml', 'utf8').match(/^version\s*=\s*"([^"]+)"/m)?.[1];
const pubkey = process.env.TAURI_UPDATER_PUBLIC_KEY || config.plugins.updater.pubkey;
const decoded = Buffer.from(pubkey, 'base64').toString();
const key = Buffer.from(decoded.trim().split('\n')[1] ?? '', 'base64');
if (!decoded.startsWith('untrusted comment:') || key.length !== 42) throw new Error('Invalid updater public key');
if (config.version !== version || pkg.version !== version || cargo !== version) throw new Error('Source versions must match the release version');
// Prevent signing with a new key that existing Pengo installations would reject.
if (pubkey !== config.plugins.updater.pubkey) throw new Error('Repository public key must match the embedded Pengo key');
const bundle = { createUpdaterArtifacts: true };
// Layer-shell desktops (KDE, Sway, Hyprland...) need libgtk-layer-shell next to the app; the
// release workflow copies it here so users have nothing to install. Local builds skip it.
const layerShell = 'src-tauri/bundle-libs/libgtk-layer-shell.so.0';
if (fs.existsSync(layerShell)) bundle.linux = { appimage: { files: { '/usr/lib/libgtk-layer-shell.so.0': 'bundle-libs/libgtk-layer-shell.so.0' } } };
else console.warn('warning: libgtk-layer-shell is not bundled; layer-shell desktops will need it installed');
fs.writeFileSync('update-build.json', JSON.stringify({version,bundle,plugins:{updater:{pubkey,requireSignedVersion:true}}},null,2)+'\n');
console.log(`Updater configuration ready for ${version}`);
