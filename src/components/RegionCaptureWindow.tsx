import { convertFileSrc } from "@tauri-apps/api/core";
import { useCallback, useEffect, useState } from "react";
import {
  cancelRegionCapture,
  commitRegionCapture,
  fetchAppBootstrapInfo,
  getRegionCaptureSession,
} from "../services/tauriApi";
import type { RegionCommitAction, RegionSessionInfo } from "../types/ipc";
import { ImageAnnotator } from "./ImageAnnotator";

interface RegionCaptureWindowProps {
  sessionId: string;
}

/** 全屏无边框微信式区域截图覆盖层窗口（支持原地微调裁剪、框选标注涂鸦、马赛克与文字） */
export function RegionCaptureWindow({ sessionId }: RegionCaptureWindowProps) {
  const [session, setSession] = useState<RegionSessionInfo | null>(null);
  const [language, setLanguage] = useState<"zh-CN" | "en-US">("zh-CN");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void Promise.all([
      getRegionCaptureSession(),
      fetchAppBootstrapInfo().catch(() => null),
    ])
      .then(([info, bootstrap]) => {
        if (!active) return;
        if (bootstrap?.language === "en-US") {
          setLanguage("en-US");
        }
        if (!info) {
          setErrorMsg("未找到活动区域截图会话");
          return;
        }
        setSession(info);
      })
      .catch((err: unknown) => {
        if (!active) return;
        setErrorMsg(String(err));
      });

    return () => {
      active = false;
    };
  }, [sessionId]);

  const handleCancel = useCallback(() => {
    void cancelRegionCapture(session?.session_id ?? sessionId);
  }, [session?.session_id, sessionId]);

  const handleCommit = useCallback(
    async (pngBase64: string, action: RegionCommitAction) => {
      await commitRegionCapture(session?.session_id ?? sessionId, pngBase64, action);
    },
    [session?.session_id, sessionId]
  );

  if (errorMsg) {
    return (
      <div className="region-root">
        <div className="annotator-error">
          <span>{errorMsg}</span>
          <button
            type="button"
            className="annotator-btn active"
            onClick={handleCancel}
          >
            {language === "en-US" ? "Close" : "关闭"}
          </button>
        </div>
      </div>
    );
  }

  if (!session) {
    return (
      <div className="region-root">
        <div className="annotator-loading">
          {language === "en-US" ? "Capturing screen…" : "正在冻结屏幕…"}
        </div>
      </div>
    );
  }

  const imageUrl = convertFileSrc(session.image_path);
  return (
    <div className="region-root">
      <ImageAnnotator
        mode="region"
        imageUrl={imageUrl}
        language={language}
        onRegionCommit={handleCommit}
        onCancel={handleCancel}
      />
    </div>
  );
}
