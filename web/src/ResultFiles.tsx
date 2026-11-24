// The files a run created or changed, offered at the end of the run.

import { useState } from "react";
import { api, isRemote } from "./api";
import { formatSize, runsCode, splitPath } from "./format";
import { Icon } from "./icons";
import { workFileTarget, type PreviewTarget } from "./previewKind";
import type { ChangedFile } from "./types";

const SHOWN = 5;

export function ResultFiles({
  taskId,
  files,
  onPreview,
}: {
  taskId: string;
  files: ChangedFile[];
  onPreview: (target: PreviewTarget) => void;
}) {
  const [all, setAll] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const shown = all ? files : files.slice(0, SHOWN);

  async function open(file: ChangedFile, reveal: boolean) {
    setError(null);
    try {
      await api.open(taskId, file.path, reveal);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    }
  }

  return (
    <section className="result-files" aria-label="결과 파일">
      <h3>
        결과 파일 <span className="count">{files.length}</span>
      </h3>
      <ul>
        {shown.map((file) => {
          const { dir, base } = splitPath(file.relative);
          return (
            <li key={file.path}>
              <span className="rf-icon">
                <Icon name="file" size={16} />
              </span>
              <button
                type="button"
                className="rf-name"
                title={`${file.path} 미리 보기`}
                onClick={() => onPreview(workFileTarget(base, file.path, file.size))}
              >
                {dir && <span className="rf-dir">{dir}</span>}
                {base}
              </button>
              <span className="rf-size">{formatSize(file.size)}</span>
              {!isRemote() && (
                <span className="rf-actions">
                  {!runsCode(base) && (
                    <button type="button" className="link" onClick={() => void open(file, false)}>
                      열기
                    </button>
                  )}
                  <button type="button" className="link" onClick={() => void open(file, true)}>
                    폴더에서 보기
                  </button>
                </span>
              )}
            </li>
          );
        })}
      </ul>
      {files.length > SHOWN && (
        <button type="button" className="link more" onClick={() => setAll((value) => !value)}>
          {all ? "접기" : `나머지 ${files.length - SHOWN}개 보기`}
        </button>
      )}
      {error && (
        <p className="menu-error" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}
