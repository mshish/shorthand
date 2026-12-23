import React, {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { StreamTextEvent } from "@/bindings";

interface StreamLaneProps {
  className: string;
  label: string;
  text: StreamTextEvent;
  /** The blinking caret, while the lane is still capturing. */
  caret: boolean;
}

/**
 * One speaker's live text in the overlay during a Meeting. Each lane scrolls
 * on its own and stays at its newest line: with one scroll area for both, the
 * first lane left the panel for good once the second filled it.
 */
export const StreamLane: React.FC<StreamLaneProps> = ({
  className,
  label,
  text,
  caret,
}) => {
  const ref = useRef<HTMLParagraphElement>(null);
  // Scrolling up to read holds the lane there until it is back at the end.
  const pinned = useRef(true);
  const lastTop = useRef(0);
  const [overflowing, setOverflowing] = useState(false);

  const follow = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    setOverflowing(el.scrollHeight > el.clientHeight + 1);
    if (pinned.current) el.scrollTop = el.scrollHeight;
  }, []);

  useLayoutEffect(follow, [follow, text]);

  // The lane gets shorter when the other speaker's first words arrive.
  useEffect(() => {
    if (!ref.current) return;
    const observer = new ResizeObserver(follow);
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, [follow]);

  const onScroll = () => {
    const el = ref.current;
    if (!el) return;
    if (el.scrollHeight - el.scrollTop - el.clientHeight <= 16) {
      pinned.current = true;
    } else if (el.scrollTop < lastTop.current) {
      // Only the user scrolls up; a resize moves the end away by itself.
      pinned.current = false;
    }
    lastTop.current = el.scrollTop;
  };

  return (
    <div className={`stream-lane ${className}`}>
      <span className="stream-lane-label">{label}</span>
      <p
        ref={ref}
        className={overflowing ? "overflowing" : ""}
        onScroll={onScroll}
      >
        <span className="committed">
          {text.committed ? text.committed + " " : ""}
        </span>
        <span className="tentative">{text.tentative}</span>
        {caret && <span className="scaret" />}
      </p>
    </div>
  );
};
