import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import FtoViewer, { type FtoViewerApi } from "./FtoViewer";
import LlSetupSection from "./LlSetupSection";
import { DEFAULT_INTERMEDIATE_ALGS } from "./algs";
import { DEFAULT_HOLD, parseExecutionHold, rotateAlgorithm } from "./rotation";
import {
  MoveEngine,
  cancelTokens,
  generateCombos,
  parseIntermediateAlgs,
  serializeIntermediateAlgs,
  tokenizeAlg,
} from "./combine";

type Solution = {
  from: string[];
  alg: string;
  rawText: string;
  moves: number;
};

const INTERMEDIATE_ALGS_KEY = "fto-combiner-intermediate-algs-v1";

function AlgCombiner({ active = true }: { active?: boolean }) {
  const [scramble, setScramble] = useState("");
  const [inputMode, setInputMode] = useState<"setup" | "alg">("setup");
  const [scrambleSignal, setScrambleSignal] = useState(0);
  const [scrambleFromSolved, setScrambleFromSolved] = useState(false);
  const [algText, setAlgText] = useState(() => {
    try {
      return localStorage.getItem(INTERMEDIATE_ALGS_KEY) ?? serializeIntermediateAlgs(DEFAULT_INTERMEDIATE_ALGS);
    } catch {
      return serializeIntermediateAlgs(DEFAULT_INTERMEDIATE_ALGS);
    }
  });
  const [saveError, setSaveError] = useState(false);
  const [executionHold, setExecutionHold] = useState(DEFAULT_HOLD);
  const [rotationInput, setRotationInput] = useState(DEFAULT_HOLD.input);
  const [useTriples, setUseTriples] = useState(false);
  const [running, setRunning] = useState(false);
  const [status, setStatus] = useState("Idle");
  const [searchError, setSearchError] = useState("");
  const [searchStats, setSearchStats] = useState<{ tested: number; elapsed: number } | null>(null);
  const [solutions, setSolutions] = useState<Solution[]>([]);

  const apiRef = useRef<FtoViewerApi | null>(null);
  const cancelRef = useRef(false);
  const foundRef = useRef<Solution[]>([]);
  const algStripesRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    try {
      localStorage.setItem(INTERMEDIATE_ALGS_KEY, algText);
      setSaveError(false);
    } catch {
      setSaveError(true);
    }
  }, [algText]);

  const { algs, algError } = useMemo(() => {
    try {
      return { algs: parseIntermediateAlgs(algText), algError: "" };
    } catch (error) {
      return { algs: {}, algError: error instanceof Error ? error.message : String(error) };
    }
  }, [algText]);
  const algNames = useMemo(() => Object.keys(algs), [algs]);

  const [facelets, setFacelets] = useState<number[]>([]);
  const handleFacelets = useCallback((next: number[]) => setFacelets(next), []);
  const handleCenterTargets = useCallback(() => {}, []);

  const applyScramble = useCallback((fromSolved = false) => {
    if (!scramble.trim() && !fromSolved) {
      return;
    }
    setScrambleFromSolved(fromSolved);
    setScrambleSignal((current) => current + 1);
  }, [scramble]);

  async function runSearch() {
    const viewer = apiRef.current;
    if (!viewer || running) {
      return;
    }
    setSearchError("");
    setSearchStats(null);
    const names = Object.keys(algs);
    if (names.length < 1) {
      setStatus("Error");
      setSearchError("Add at least one intermediate algorithm.");
      return;
    }

    const engine = new MoveEngine((token) => viewer.getFaceletTransition(token));
    const unknown = new Set<string>();
    for (const name of names) {
      for (const token of tokenizeAlg(algs[name])) {
        if (!engine.transition(token)) {
          unknown.add(token);
        }
      }
    }
    if (unknown.size > 0) {
      setStatus("Error");
      setSearchError(`Unknown moves: ${[...unknown].join(", ")}`);
      return;
    }

    const useT = useTriples;
    const base = viewer.getFacelets();
    const gen = generateCombos(algs, useT);

    cancelRef.current = false;
    foundRef.current = [];
    setSolutions([]);
    setRunning(true);
    setStatus("Searching");
    setSearchStats({ tested: 0, elapsed: 0 });

    const startedAt = performance.now();
    let tested = 0;
    let done = false;

    try {
      while (!done && !cancelRef.current) {
        const batchEnd = tested + 2000;
        while (tested < batchEnd) {
          const next = gen.next();
          if (next.done) {
            done = true;
            break;
          }
          const candidate = next.value;
          tested += 1;
          if (engine.solves(base, candidate.tokens)) {
            const cancelled = cancelTokens(candidate.tokens);
            const solution: Solution = {
              from: candidate.names,
              alg: cancelled.join(" "),
              rawText: candidate.text,
              moves: cancelled.length,
            };
            foundRef.current.push(solution);
            setSolutions((prev) => [...prev, solution]);
          }
        }
        setSearchStats({ tested, elapsed: (performance.now() - startedAt) / 1000 });
        if (!done && !cancelRef.current) {
          await new Promise((resolve) => setTimeout(resolve, 0));
        }
      }
    } catch (error) {
      setSearchError(error instanceof Error ? error.message : String(error));
      setSearchStats({ tested, elapsed: (performance.now() - startedAt) / 1000 });
      setRunning(false);
      setStatus("Error");
      return;
    }

    const elapsed = (performance.now() - startedAt) / 1000;
    setSearchStats({ tested, elapsed });
    setRunning(false);

    if (cancelRef.current) {
      setStatus("Stopped");
      return;
    }

    const found = foundRef.current
      .slice()
      .sort((a, b) => a.moves - b.moves || a.alg.localeCompare(b.alg));
    setSolutions(found);
    if (found.length === 0) {
      setStatus("Not found");
    } else {
      setStatus("Done");
    }
  }

  function stopSearch() {
    cancelRef.current = true;
    setStatus("Stopping");
  }

  return (
    <>
      <section className="workspace">
        <div className="input-pane">
          <div className="setup-row">
            <div className="field">
              <span className="input-mode-toggle">
                <button type="button" className={inputMode === "setup" ? "active" : ""}
                  aria-pressed={inputMode === "setup"} onClick={() => setInputMode("setup")}>
                  Setup Move
                </button>
                <span>/</span>
                <button type="button" className={inputMode === "alg" ? "active" : ""}
                  aria-pressed={inputMode === "alg"} onClick={() => setInputMode("alg")}>
                  alg
                </button>
              </span>
              <input
                aria-label={inputMode === "alg" ? "Algorithm to solve" : "Setup moves"}
                value={scramble}
                onChange={(event) => setScramble(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    applyScramble(event.shiftKey);
                  }
                }}
                placeholder="e.g. BR U BR' U' R L' D"
                spellCheck={false}
                autoComplete="off"
              />
            </div>
            <button className="secondary" title="Apply to the current puzzle; Shift-click to start from solved" onClick={(event) => applyScramble(event.shiftKey)}>
              Apply
            </button>
          </div>

          <FtoViewer
            setup={scramble}
            inputMode={inputMode}
            applySignal={scrambleSignal}
            applyFromSolved={scrambleFromSolved}
            lastLayerMode={false}
            onFacelets={handleFacelets}
            onCenterTargets={handleCenterTargets}
            viewerApiRef={apiRef}
            active={active}
            footer={
              <div className="solver-output combiner-output">
                <div className="combiner-results-toolbar">
                  <div className="combiner-results-summary">
                    <h2>Solutions</h2>
                    <span role={searchError ? "alert" : "status"}>
                      {searchError || <>{status} · {solutions.length} found{searchStats &&
                        <> · {searchStats.tested.toLocaleString()} tested · {searchStats.elapsed.toFixed(2)}s</>}</>}
                    </span>
                  </div>
                  <label className="combiner-hold">
                    Output hold
                    <input
                      className="output-rotation"
                      aria-label="Combiner output hold: original faces at U and F"
                      aria-invalid={!parseExecutionHold(rotationInput)}
                      title="Original faces at U,F. For example U,F or R,F."
                      value={rotationInput}
                      spellCheck={false}
                      autoComplete="off"
                      autoCapitalize="characters"
                      onChange={(event) => {
                        setRotationInput(event.target.value);
                        const hold = parseExecutionHold(event.target.value);
                        if (hold) setExecutionHold(hold);
                      }}
                      onBlur={() => setRotationInput(executionHold.input)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter" || event.key === "Escape") {
                          setRotationInput(executionHold.input);
                          event.currentTarget.blur();
                        }
                      }}
                    />
                    <span>{executionHold.notation}</span>
                  </label>
                </div>
                <div className="combiner-results-scroll">
                  <table className="combiner-results-table" aria-label="Combination solutions">
                    <thead><tr>
                      <th scope="col">#</th><th scope="col">Algorithm</th><th scope="col">Moves</th>
                      <th scope="col">Combined from</th>
                    </tr></thead>
                    <tbody>
                      {solutions.length === 0 ? (
                        <tr><td colSpan={4} className="combiner-results-empty">
                          {running ? "Searching for combinations…" : status === "Not found" ? "No combinations found." : "Solutions will appear here."}
                        </td></tr>
                      ) : solutions.map((solution, index) => (
                        <tr key={`${solution.rawText}-${index}`}>
                          <td>{index + 1}</td>
                          <td className="combiner-algorithm">
                            <span>{rotateAlgorithm(solution.alg, executionHold) || "Identity"}</span>
                          </td>
                          <td>{solution.moves}</td>
                          <td>{solution.from.join(" + ")}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            }
          />
        </div>

        <div className="control-pane">
          <section className="tool-section">
            <div className="section-heading">
              <h2>Intermediate Algs</h2>
            </div>
            <div className="alg-editor">
              <div className="alg-editor-stripes" ref={algStripesRef} aria-hidden="true">
                {algText.split("\n").map((line, index) => (
                  <div className="alg-editor-line" key={index}>{line || "\u00a0"}</div>
                ))}
              </div>
              <textarea
                className="alg-editor-input"
                aria-label="Intermediate algorithms"
                placeholder="One algorithm per line (optional name: moves)"
                value={algText}
                onChange={(event) => setAlgText(event.target.value)}
                onScroll={(event) => {
                  if (algStripesRef.current) {
                    algStripesRef.current.scrollTop = event.currentTarget.scrollTop;
                  }
                }}
                spellCheck={false}
                autoComplete="off"
              />
            </div>
            <div className="hint">
              {algNames.length} alg{algNames.length === 1 ? "" : "s"} parsed.
            </div>
            {algError && <div className="state-error">{algError}</div>}
            {saveError && <div className="state-error">Edits could not be saved on this device.</div>}
          </section>

          <LlSetupSection facelets={facelets} viewerApiRef={apiRef} />

          <section className="tool-section solve-options">
            <div className="section-heading">
              <h2>Combine</h2>
            </div>
            <div className="option-list">
              <label className="check">
                <input
                  type="checkbox"
                  checked={useTriples}
                  onChange={(event) => setUseTriples(event.target.checked)}
                />
                Also try 3-alg combinations
              </label>
            </div>
            <div className="actions-row">
              <button
                className={running ? "primary stop" : "primary"}
                onClick={running ? stopSearch : runSearch}
                disabled={algNames.length < 1 && !running}
              >
                {running ? "Stop" : "Find combinations"}
              </button>
            </div>
            {algNames.length < 1 ? (
              <div className="state-error">Add at least one intermediate alg.</div>
            ) : null}
          </section>
        </div>
      </section>
    </>
  );
}

export default AlgCombiner;
