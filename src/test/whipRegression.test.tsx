import { expect, it, vi } from "vitest";
import { createBrowserApi } from "../lib/browserEngine";
import { buildDiagnosticBundle, EXPORT_FAILURE, type DiagnosticBundleInput } from "../lib/diagnostics";

async function input(): Promise<DiagnosticBundleInput> {
  const browser = createBrowserApi();
  return {
    mode: "browser", os: "browser", exportedAtMs: 1,
    outputSettings: (await browser.getProject()).output,
    outputStatus: await browser.getOutputStats(),
  };
}

it("protects escaped JSON credentials and Location paths repeated outside the log", async () => {
  const base = await input();
  const log = '{"log":"{\\"credential\\":\\"turn_sec_99\\",\\"location\\":\\"https://whip.example.com/s/loc_sec_99\\"}"} turn_sec_99 loc_sec_99';
  const exportLog = (streamingError: string) =>
    buildDiagnosticBundle({ ...base, outputStatus: { ...base.outputStatus, streamingError } });
  // The single-letter path segment "s" occurs in required schema keys.
  expect(() => exportLog(log)).toThrow(EXPORT_FAILURE);
  const bundle = exportLog(log.replace("/s/", "/sessions/"));
  expect(bundle).not.toContain("turn_sec_99");
  expect(bundle).not.toContain("loc_sec_99");
});

it("checks decoded subsegments even for a directly supplied endpoint", async () => {
  const base = await input();
  const singleStreamUrl = "whips://host/publish/opaque%2Fbrowser";
  expect(() => buildDiagnosticBundle({ ...base, singleStreamUrl })).toThrow(EXPORT_FAILURE);
});

it.each([
  String.raw`{"log":"{\"credential\":\"browser\"}"}`,
  String.raw`{"log":"{\"credential\":\"app\\\":{\\\"name\"}"}`,
  String.raw`{"log":"{\"location\":\"https://host/sessions/browser\"}"}`,
  String.raw`Link: <turn:t.example.net:3478>; rel="ice-server"; credential="app\":{\"name"`,
  String.raw`Link: <turn:t.example.net:3478>; rel="ice-server"; username="app\":{\"name"`,
  "Location: https://host/whip/resource/opaque%2Fbrowser",
  "Location: https://host/sessions/opaque%2Fbrowser (ok)",
  "(whips://host/publish/browser)",
])("rejects export when a parsed secret collides with the bundle in %s", async (candidate) => {
  const base = await input();
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] })).toThrow(EXPORT_FAILURE);
});

it.each([
  ["escaped quoted Link parameters", String.raw`{"log":"Link: <turn:t.example.net:3478>; rel=\"ice-server\"; username=\"user_9\"; credential=\"@\""}`],
  ["escaped quoted username", String.raw`{"log":"username=\"@\""}`],
  ["unquoted credential in JSON", `{"log":"Link: <turn:t.example.net:3478>; rel=ice-server; username=user_9; credential=@"}`],
  ["JSON newline after Location", String.raw`{"err":"201 Location: https://whip.example.com/sessions/@\nDELETE https://whip.example.com/sessions/@"}`],
  ["JSON quote after a WHIP URL", String.raw`{"log":"{\"url\":\"whips://live.example.com/publish/@\"}"}`],
  ["escaped slashes in Location", String.raw`{"err":"Location: https:\/\/whip.example.com\/sessions\/@"}`],
  ["escaped query in Location", String.raw`{"err":"Location: https://whip.example.com/sessions?expiry=opaque\u0026sig=@"}`],
  ["doubly nested JSON", String.raw`{"a":"{\"b\":\"{\\\"credential\\\":\\\"@\\\"}\"}"}`],
  ["separator after a WHIP URL", "[whips://host/publish/@,whips://host/publish/other_9]"],
])("registers the exact secret of %s", async (_, log) => {
  const base = await input();
  const exportLog = (secret: string) => buildDiagnosticBundle({
    ...base, secretCandidates: [],
    outputStatus: { ...base.outputStatus, streamingError: log.replaceAll("@", secret) },
  });
  // Export succeeds for a distinct secret, and only the registered secret can collide.
  expect(exportLog("sec_tok_123")).not.toContain("sec_tok_123");
  expect(() => exportLog("schema_version")).toThrow(EXPORT_FAILURE);
});

it.each(["credential", "username", "location"])("registers escaped and plain spellings of %s", async (field) => {
  const base = await input();
  const candidate = (tail: string) => String.raw`{"log":"{\"${field}\":\"` + tail + String.raw`\"}"}`;
  const secret = String.raw`ab\\\"TURN_SECRET_TAIL`;
  for (const streamingError of [candidate(secret), 'ab"TURN_SECRET_TAIL', secret]) {
    for (const secretCandidates of [[], [candidate(secret)]]) {
      const bundle = buildDiagnosticBundle({
        ...base, secretCandidates, outputStatus: { ...base.outputStatus, streamingError },
      });
      expect(bundle).not.toContain("TURN_SECRET_TAIL");
    }
  }
  // The fully unescaped value is `app":{"name`, which is part of every bundle.
  const collision = candidate(String.raw`app\\\":{\\\"name`);
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [collision] })).toThrow(EXPORT_FAILURE);
  expect(() => buildDiagnosticBundle({
    ...base, secretCandidates: [], outputStatus: { ...base.outputStatus, streamingError: collision },
  })).toThrow(EXPORT_FAILURE);
});

it("fails closed for the single-letter TURN username of the S9 report", async () => {
  const base = await input();
  const streamingError = '{"log":"Link: <turn:t.example.net:3478>; rel=\\"ice-server\\"; username=\\"u\\"; credential=\\"turn_sec_1\\""}';
  // "u" occurs in required schema keys.
  expect(() => buildDiagnosticBundle({
    ...base, secretCandidates: [], outputStatus: { ...base.outputStatus, streamingError },
  })).toThrow(EXPORT_FAILURE);
});

it.each([",", ";", ")", "'"])("keeps an interior %s in unquoted URLs", async (c) => {
  const base = await input();
  const exportLog = (streamingError: string) => buildDiagnosticBundle({
    ...base, secretCandidates: [], outputStatus: { ...base.outputStatus, streamingError },
  });
  for (const prefix of ["Location: https://host/sessions/", "whips://host/publish/", "GET /whip/resource/"]) {
    expect(exportLog(`${prefix}abc_9${c}SECRET_TAIL${c} next`)).not.toContain("SECRET_TAIL");
    // The text after the punctuation belongs to the URL.
    expect(() => exportLog(`${prefix}abc_9${c}x/schema_version${c} next`)).toThrow(EXPORT_FAILURE);
  }
  // Trailing punctuation alone is not a secret.
  expect(() => exportLog(`Location: https://host/sessions/${c} next`)).not.toThrow();
});

it("omits raw and decoded TURN and resource values from browser errors", async () => {
  const base = await input();
  const exportWithPrefix = (prefix: string) => buildDiagnosticBundle({
    ...base,
    secretCandidates: [
      String.raw`Link: <turn:t.example.net:3478>; rel="ice-server"; credential="p\"w"`,
      "Location: https://whip.example.com/whip/resource/" + prefix + "%2Fsec_9",
    ],
    outputStatus: { ...base.outputStatus, streamingError: 'TURN failed: p"w\nsession id/sec_9 failed' },
  });
  // Decoded "id" collides with "width". A distinct prefix permits export.
  expect(() => exportWithPrefix("id")).toThrow(EXPORT_FAILURE);
  const bundle = exportWithPrefix("opaque");
  for (const value of ['p"w', String.raw`p\"w`, "id%2Fsec_9", "id/sec_9", "sec_9"]) {
    expect(bundle).not.toContain(value);
  }
});

it.each([
  '{"location":[]}', '{"location":{}}', '{"location": [], "x":1}', '{"credential":[]}', '{"username":{}}',
  String.raw`{"log":"Location:\r\n"}`, '{"log":"Location: ","x":1}',
  '{"location":null}', '{"credential":true,"username":false}', String.raw`{"log":"{\"location\":null}"}`,
])("does not register the JSON structure of %s", async (candidate) => {
  const base = await input();
  // Every bundle contains `[`, `{`, `}` and `,`.
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] })).not.toThrow();
});

it.each([
  ["several cuts", "201 (Location: https://whip.example.com/v1,2/uid/@);next=1", ["sec_tok_123"]],
  ["several cuts before a query", "201 (Location: https://whip.example.com/v1,2/uid?token=@);x", ["sec_tok_123"]],
  ["an inner piece", "Location: https://whip.example.com/sessions/v1,@;x", ["sec_tok_123"]],
  ["an escaped header break", String.raw`{"err":"HTTP/1.1 201 Created\r\nLocation: https://whip.example.com/sessions/@\r\nDELETE https://whip.example.com/sessions/@"}`, ["sec_tok_123"]],
  ["escaped pretty-printed JSON", String.raw`{"log":"{\n\"credential\":\n\"@\"\n}"}`, ["TURN_SECRET_TAIL"]],
  ["doubly escaped breaks", String.raw`a\\ncredential=\\r\\n@`, ["TURN_SECRET_TAIL"]],
  ["an escaped WHIP query", String.raw`{"e":"whips://live.example.com/publish/@\u003fsig=@"}`, ["sec_9", "sec_8"]],
  ["escaped WHIP slashes", String.raw`{"e":"whips://live.example.com\/publish\/@\/ingest_9"}`, ["sec_tok_123"]],
  ["an escaped resource query", String.raw`{"e":"GET /whip/resource/@\u003fsig=@"}`, ["sec_9", "sec_8"]],
  ["an authority-only query", "Location: https://whip.example.com?token=@", ["sec_tok_123"]],
  ["an authority-only fragment", "Location: https://whip.example.com#@", ["frag_sec"]],
  ["an inner query piece", "Location: https://whip.example.com/sessions?token=v1,@;x", ["sec_tok_123"]],
  ["an inner fragment piece", "Location: https://whip.example.com#v1,@;x", ["sec_tok_123"]],
  ["a padded query piece", "Location: https://whip.example.com/sessions?token=v1,@==);next=opaque_9", ["sec_tok_123"]],
  ["a later query pair", "Location: https://whip.example.com/sessions?auth_9=v1;sig=@,x", ["sec_tok_123"]],
  ["a single-quoted resource", "DELETE 'https://whip.example.com/whip/resource/@';next=1", ["sec_tok_123"]],
  ["a single-quoted URL in nested JSON", String.raw`{"a":"{\"err\":\"'whips://host/publish/@\\\\u003fsig=@'\"}"}`, ["sec_9", "sec_8"]],
  ["a literal no-break space", "credential=\u00a0@", ["sec_nbsp_1"]],
  ["an ideographic space", "location:\u3000@", ["sec_nbsp_1"]],
  ["an escaped no-break space", String.raw`{"log":"credential=\u00a0@"}`, ["sec_nbsp_2"]],
  ["a doubly escaped no-break space", String.raw`{"log":"credential=\\u00A0@"}`, ["sec_nbsp_2"]],
])("registers every secret of %s", async (_, template, secrets) => {
  const base = await input();
  const fill = (values: string[]) => {
    let n = 0;
    return template.replace(/@/g, () => values[Math.min(n++, values.length - 1)]!);
  };
  const exportWith = (candidate: string, streamingError: string) => buildDiagnosticBundle({
    ...base, secretCandidates: [candidate], outputStatus: { ...base.outputStatus, streamingError },
  });
  const bundle = exportWith(fill(secrets), `DELETE ${secrets.join(" ")} failed`);
  for (const [i, secret] of secrets.entries()) {
    expect(bundle).not.toContain(secret);
    // A schema key in place of one secret collides only if that secret is registered.
    const collision = fill(secrets.map((s, j) => (i === j ? "schema_version" : s)));
    expect(() => exportWith(collision, "failed")).toThrow(EXPORT_FAILURE);
  }
});

it("fails closed when an escaped WHIP path contains a schema word", async () => {
  const base = await input();
  // The path segment "stream" occurs in required schema keys.
  const candidate = '{"e":"whips://live.example.com\\/publish\\/sec_tok_123\\/stream"}';
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] })).toThrow(EXPORT_FAILURE);
});

it("treats a field before a line break and another header as empty", async () => {
  const base = await input();
  const exportWith = (candidate: string) => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] });
  for (const br of ["\r\n", String.raw`\r\n`]) {
    // Neither the header name nor its value belongs to the empty field.
    expect(() => exportWith(`Location: ${br}live: 1`)).not.toThrow();
    expect(() => exportWith(`username=${br}credential=schema_version`)).toThrow(EXPORT_FAILURE);
    expect(() => exportWith(`credential=${br}schema_version`)).toThrow(EXPORT_FAILURE);
  }
});

it("registers quoted values of JSON punctuation or literals", async () => {
  const base = await input();
  const exportWith = (candidate: string) => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] });
  // The bundle never contains `::::`, so check that the parsed value reaches the registry.
  const add = vi.spyOn(Set.prototype, "add");
  try {
    exportWith('credential="::::"');
    expect(add.mock.calls.flat()).toContain("::::");
  } finally {
    add.mockRestore();
  }
  // Every bundle contains these values.
  for (const candidate of ['credential=":{"', '{"credential":"},"}', '{"location":"null"}'])
    expect(() => exportWith(candidate)).toThrow(EXPORT_FAILURE);
});

it.each([
  "Location: [REDACTED]", "credential: [REDACTED]", 'username="[REDACTED]"', "(whips://[REDACTED])", "whip://[REDACTED]",
  "Location: [REDACTED]);next=1",
])("does not register the masked value of %s", async (log) => {
  const base = await input();
  for (const singleStreamUrl of ["whips://live.example.com/publish/sec_9", "whip://127.0.0.1/publish/sec_9"]) {
    const bundle = buildDiagnosticBundle({
      ...base, singleStreamUrl, secretCandidates: [log], outputStatus: { ...base.outputStatus, streamingError: log },
    });
    expect(bundle).toContain("://[REDACTED]");
  }
});

/** Every value that an export with `candidate` checks for, whether or not the export succeeds. */
async function registered(candidate: string) {
  const base = await input();
  const add = vi.spyOn(Set.prototype, "add");
  try {
    buildDiagnosticBundle({ ...base, secretCandidates: [candidate] });
  } catch {
    // A short part of the URL can also occur in the bundle.
  }
  const values = add.mock.calls.flat();
  add.mockRestore();
  return values;
}

it.each([
  ["a line break before the colon", '{"credential"\n:"secret_nl_1"}', ["secret_nl_1"]],
  ["CRLF before the colon", '{"location"\r\n:"secret_nl_1"}', ["secret_nl_1"]],
  ["a Unicode space before the colon", '{"username"\u3000:"secret_nl_1"}', ["secret_nl_1"]],
  ["an escaped line break before the equals sign", String.raw`{"log":"credential\n=secret_nl_1"}`, ["secret_nl_1"]],
  ["escaped pretty-printed JSON", String.raw`{"log":"{\"credential\"\r\n\t:\"secret_nl_1\"}"}`, ["secret_nl_1"]],
  ["a single-quoted Location in nested JSON", String.raw`{"a":"{\"err\":\"Location: 'https://host/sessions/sec_9\\u003fsig=sec_8'\"}"}`, ["sec_9", "sec_8"]],
  ["a single-quoted username in nested JSON", String.raw`{"a":"{\"log\":\"username='a\\\\u0040b'\"}"}`, ["a@b"]],
  ["an escaped single quote in JSON", String.raw`{"log":"credential='p\\'w_SECRET'"}`, ["p'w_SECRET"]],
  ["an escaped single quote in nested JSON", String.raw`{"a":"{\"log\":\"credential='p\\\\'w_SECRET'\"}"}`, ["p'w_SECRET"]],
  ["a string that ends in a backslash", String.raw`{"dir":"C:\\","username":",,,,","x":1}`, [",,,,"]],
  ["an escaped quote in an earlier string", String.raw`{"size":"5\" disk","log":"{\"username\":\",,,,\",\"x\":1}"}`, [",,,,"]],
  ["a quoted query value", "201 (Location: https://host/s?token='ab,cd');next=1", ["ab,cd"]],
  ["a quoted path segment", "201 (Location: https://host/s/'sec_tok_123:');next=1", ["sec_tok_123:", "sec_tok_123"]],
  ["a parenthesized path segment", "Location: https://host/s/(sec_9)", ["sec_9"]],
  ["a bracketed path segment", "Location: https://host/s/['sec_9'],x", ["sec_9"]],
  ["a quoted fragment", "Location: https://host/s#'ab,cd';x", ["ab,cd"]],
  ["a later quoted value", "Location: https://host/s/v1,'ab,cd';x", ["ab,cd"]],
])("registers the exact value of %s", async (_, candidate, secrets) => {
  expect(await registered(candidate)).toEqual(expect.arrayContaining(secrets));
});

it.each([
  ["Location: https://host/sessions/);x", "x"],
  ["Location: https://host/sessions/v1,2", "2"],
  ["Location: https://host/sessions/','whips://host/y", "whips"],
  ["Location: https://host/sessions/sec_9,status: 5", "status"],
  ["Location: [REDACTED]);next=1", "REDACTED"],
  ['credential="abc/schema_version"', "schema_version"],
])("does not register the unrelated text of %s", async (candidate, other) => {
  expect(await registered(candidate)).not.toContain(other);
});

it.each(["WHIPS://[REDACTED]", "Whips://[REDACTED]", "whips://[REDACTED]"])("treats %s as masked", async (url) => {
  const base = await input();
  // The encoded spelling is registered only for a value that is not masked.
  expect(await registered(url)).not.toContain(encodeURIComponent(url));
  expect(() => buildDiagnosticBundle({ ...base, singleStreamUrl: url })).not.toThrow();
  const bundle = buildDiagnosticBundle({
    ...base, singleStreamUrl: "WHIPS://live.example.com/publish/sec_9", secretCandidates: [url],
  });
  expect(bundle).toContain('"whips://[REDACTED]"');
});

it.each(["[redacted]", "[Redacted]", "[REDACTED]"])("does not register the marker %s", async (marker) => {
  const base = await input();
  const secretCandidates = [
    `Location: ${marker}`, `Location: https://host/sess_9/${marker}`, `Location: https://host/sess_9/${marker});next=1`,
  ];
  const word = marker.slice(1, -1);
  for (const candidate of secretCandidates) {
    expect(await registered(candidate)).not.toContain(word);
  }
  const bundle = buildDiagnosticBundle({ ...base, singleStreamUrl: "whips://live.example.com/live_9/key_9", secretCandidates });
  expect(bundle).toContain('"whips://[REDACTED]"');
});

it.each([
  String.raw`{"log":"Location: \\","a":"/schema_version/b"}`,
  String.raw`{"log":"credential=\\","a":"/schema_version/b"}`,
  String.raw`{"a":"{\"log\":\"Location: \\\\\",\"a\":\"/schema_version/b\"}"}`,
  String.raw`{"log":"msg='Location: \\'","a":"/schema_version/b"}`,
  String.raw`{"log":"msg='Location: \\\\'","a":"/schema_version/b"}`,
  String.raw`{"log":"msg='credential=\\\\'","a":"//h/schema_version/b"}`,
])("ends the value at the closing quote of %s", async (candidate) => {
  const base = await input();
  const values = await registered(candidate);
  expect(values).toContain("\\");
  expect(values).not.toContain("schema_version");
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] })).not.toThrow();
});

it("keeps a value after backslashes and a quote when no JSON string is open", async () => {
  expect(await registered(String.raw`credential=\\"sec_tok_123\\"`)).toContain("sec_tok_123");
});

it.each([
  'credential="https://host/abc/@"',
  'credential="//host/abc/@"',
  String.raw`{"credential":"\/whip\/resource\/@"}`,
  String.raw`{"username":"\/WHIP\/Resource\/@"}`,
  "credential=https://host/abc(@",
])("registers the segments of the URL-shaped value in %s", async (template) => {
  const base = await input();
  const exportWith = (secret: string) => buildDiagnosticBundle({
    ...base, secretCandidates: [template.replace("@", secret)],
    outputStatus: { ...base.outputStatus, streamingError: "DELETE sec_tok_123 failed" },
  });
  expect(await registered(template.replace("@", "sec_tok_123"))).toContain("sec_tok_123");
  expect(exportWith("sec_tok_123")).not.toContain("sec_tok_123");
  expect(() => exportWith("schema_version")).toThrow(EXPORT_FAILURE);
});

it.each([
  [String.raw`{"log":"msg='credential=\\'a,b\\''","x":1}`, "a,b"],
  [String.raw`msg='credential=\'a,b\''`, "a,b"],
  [String.raw`{"log":"can't: credential=\\'a,b\\'","x":1}`, "a,b"],
])("keeps the escaped single-quoted value of %s", async (candidate, secret) => {
  expect((await registered(candidate)).some((v) => typeof v === "string" && v.startsWith(secret))).toBe(true);
});

it.each([
  String.raw`{"username":"\/WHIP\/Resource\/sec_tok_123"}`,
  String.raw`{"location":"https://host/schema_version/WHIP\/Resource\/sec_tok_123"}`,
  String.raw`{"credential":"https://host/schema_version/WHIP\/Resource\/sec_tok_123"}`,
  String.raw`{"log":"Location: https://host/schema_version/WHIP\/Resource\/sec_tok_123"}`,
  String.raw`{"a":"{\"location\":\"https://host/schema_version/WHIP\\\/Resource\\\/sec_tok_123\"}"}`,
  'credential="https://host/schema_version/WHIP/Resource/sec_tok_123"',
  'credential="https://host/schema_version/whip/resource/sec_tok_123"',
])("strips the resource prefix of %s in any case", async (candidate) => {
  const base = await input();
  const values = await registered(candidate);
  expect(values).toContain("sec_tok_123");
  for (const other of ["WHIP", "Resource", "whip", "resource", "schema_version"]) expect(values).not.toContain(other);
  const bundle = buildDiagnosticBundle({
    ...base, singleStreamUrl: "whips://live.example.com/live_9/key_9", secretCandidates: [candidate],
  });
  expect(bundle).toContain('"whips://[REDACTED]"');
});

it.each(["credential", "username", "location"])("registers the userinfo of an escaped WHIP URL in %s", async (field) => {
  const base = await input();
  const template = String.raw`{"${field}":"whips:\/\/user_9:sec_tok_123@host\/app_9"}`;
  expect(await registered(template)).toEqual(expect.arrayContaining(["user_9", "sec_tok_123", "app_9"]));
  for (const secret of ["user_9", "sec_tok_123"]) {
    const secretCandidates = [template.replace(secret, "schema_version")];
    expect(() => buildDiagnosticBundle({ ...base, secretCandidates })).toThrow(EXPORT_FAILURE);
  }
});

it.each([
  [String.raw`{"log":"msg='Location: \\' (can't retry)","a":"/schema_version/b"}`, "\\"],
  [String.raw`{"log":"msg='Location: \\' and 'more'","a":"/schema_version/b"}`, "\\"],
  [String.raw`{"log":"dir='C:\\' msg=' Location: \\\\'","a":"/schema_version/b"}`, "\\"],
  [String.raw`{"log":"dir='C:\\' msg='[1] Location: \\'","a":"/schema_version/b"}`, "\\"],
  [String.raw`{"log":"msg='Location: \\'https://host/s\\\\\\''","a":"/schema_version/b"}`, "https://host/s\\"],
  [String.raw`{"log":"credential='abc_9","a":"//h/schema_version/it's"}`, "abc_9"],
])("keeps the single-quoted value inside the JSON string of %s", async (candidate, secret) => {
  const base = await input();
  const values = await registered(candidate);
  expect(values).toContain(secret);
  expect(values).not.toContain("schema_version");
  // Only the forms of the whole candidate, which start with `{`, may hold the next field.
  const swallowed = values.filter((v) => typeof v === "string" && v.includes("schema_version") && !/^(?:\{|%7B)/.test(v));
  expect(swallowed).toEqual([]);
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] })).not.toThrow();
});

it.each([
  [String.raw`credential=\'p\\\'w_9\'`, String.raw`p\\\'w_9`],
  [`5" disk credential='a"w_9' x`, 'a"w_9'],
])("registers the whole single-quoted value of %s", async (candidate, secret) => {
  expect(await registered(candidate)).toContain(secret);
});

it.each([
  "Location: https://host/schema_version/notwhip/resource/sec_9",
  String.raw`{"location":"https:\/\/host\/schema_version\/notwhip\/resource\/sec_9"}`,
])("does not strip a resource prefix inside another segment of %s", async (candidate) => {
  const base = await input();
  // Without the prefix every segment is opaque, so none of them may be skipped.
  expect(await registered(candidate)).toEqual(
    expect.arrayContaining(["schema_version", "notwhip", "resource", "sec_9"]),
  );
  expect(() => buildDiagnosticBundle({ ...base, secretCandidates: [candidate] })).toThrow(EXPORT_FAILURE);
});

it("strips a whole resource prefix after a similar segment", async () => {
  const values = await registered("Location: https://host/schema_version/notwhip/resource/a/whip/resource/sec_9");
  expect(values).toContain("sec_9");
  expect(values).not.toContain("schema_version");
});

it.each([
  String.raw`{"location":"https://host/schema_version/WHIP\u002fResource\u002fsec_9"}`,
  String.raw`{"credential":"https://host/schema_version/WHIP\u002fResource\u002fsec_9"}`,
  String.raw`{"log":"Location: https://host/schema_version/WHIP\u002fResource\u002fsec_9"}`,
  String.raw`{"a":"{\"location\":\"https://host/schema_version/WHIP\\u002fResource\\u002fsec_9\"}"}`,
])("splits the URL of %s only after unescaping every layer", async (candidate) => {
  const base = await input();
  const values = await registered(candidate);
  expect(values).toContain("sec_9");
  expect(values).not.toContain("schema_version");
  const bundle = buildDiagnosticBundle({
    ...base, singleStreamUrl: "whips://live.example.com/live_9/key_9", secretCandidates: [candidate],
  });
  expect(bundle).toContain('"whips://[REDACTED]"');
});

it("registers no partly escaped segments of a URL in nested JSON", async () => {
  const values = await registered(String.raw`{"outer":"{\"location\":\"https:\\/\\/example.com\\/whip\\/tok123\"}"}`);
  expect(values).toEqual(expect.arrayContaining(["https://example.com/whip/tok123", "tok123"]));
  for (const other of ["\\", "https:\\", "example.com\\", "whip\\", "example.com"]) expect(values).not.toContain(other);
});
