// Native JavaScriptCore JSON parser, available on supported macOS versions.
function run(argv) {
    var selected = JSON.parse(argv[0]);
    var version = argv[1];
    var names = ["vpn-split-macos-universal.tar.gz", "vpn-split-macos-universal.tar.gz.sha256"];
    function integer(n) { return typeof n === "number" && isFinite(n) && Math.floor(n) === n && n > 0 && n <= 9007199254740991; }
    function asset(a, index) {
        var limit = index === 0 ? 67108864 : 1024;
        return a && integer(a.id) && integer(a.size) && a.size <= limit && a.name === names[index] &&
            a.browser_download_url === "https://github.com/dennisyang101/vpn-split/releases/download/v" + version + "/" + names[index];
    }
    if (!/^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/.test(version) ||
        selected.version !== version || !integer(selected.release_id) || !asset(selected.archive, 0) || !asset(selected.checksum, 1) ||
        selected.archive.id === selected.checksum.id) { throw new Error("invalid pinned release identity"); }
    if (argv[2] === "id") { return String(selected.release_id); }
    if (argv[2] !== "verify") { throw new Error("invalid metadata action"); }
    ObjC.import("Foundation");
    var data = $.NSString.stringWithContentsOfFileEncodingError(argv[3], $.NSUTF8StringEncoding, null);
    if (!data) { throw new Error("cannot read release metadata"); }
    var actual = JSON.parse(ObjC.unwrap(data));
    if (actual.id !== selected.release_id || actual.tag_name !== "v" + version || actual.draft !== false || actual.prerelease !== false ||
        !Array.isArray(actual.assets)) { throw new Error("release changed or is not stable"); }
    [selected.archive, selected.checksum].forEach(function (expected, index) {
        var found = actual.assets.filter(function (a) { return a.name === names[index]; });
        if (found.length !== 1 || !asset(found[0], index) || found[0].id !== expected.id || found[0].size !== expected.size) {
            throw new Error("selected asset changed");
        }
    });
    return "verified-release";
}
