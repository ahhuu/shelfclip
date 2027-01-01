import {
  closestCenter,
  DndContext,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from "@dnd-kit/core";
import {
  SortableContext,
  verticalListSortingStrategy,
} from "@dnd-kit/sortable";
import { useI18n } from "../i18n";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";
import type { ClipItem } from "../types/clip";
import type { CopyMode, QueueOrder } from "../types/ipc";
import { ClipCard } from "./ClipCard";

interface ClipListProps {
  onTriggerItem: (item: ClipItem, mode: CopyMode) => Promise<void>;
}

/** 双区卡片列表容器：接入 dnd-kit 区内拖拽排序（6px 激活阈值防误触） */
export function ClipList({ onTriggerItem }: ClipListProps) {
  const items = useClipStore((s) => s.items);
  const activeZone = useClipStore((s) => s.activeZone);
  const selectedIds = useClipStore((s) => s.selectedIds);
  const focusedId = useClipStore((s) => s.focusedId);
  const searchQuery = useClipStore((s) => s.searchQuery);
  const reorderZone = useClipStore((s) => s.reorderZone);
  const bootstrapInfo = useUiStore((s) => s.bootstrapInfo);
  const { t } = useI18n();

  const isQueueMode =
    (bootstrapInfo?.queue_mode_enabled ?? false) && activeZone === "queue";
  const queueOrder: QueueOrder = bootstrapInfo?.queue_order ?? "fifo";

  const sensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: { distance: 6 },
    })
  );

  const zoneItems = items.filter((item) => item.zone === activeZone);
  const selectedSet = new Set(selectedIds);

  // 计算队列消费顺序徽标（FIFO 自下而上 1,2,3...；LIFO 自上而下 1,2,3...）
  const queueIndexById = new Map<string, number>();
  if (isQueueMode) {
    let seq = 1;
    if (queueOrder === "fifo") {
      for (let i = zoneItems.length - 1; i >= 0; i--) {
        const candidate = zoneItems[i];
        if (candidate && candidate.consumed_at === null) {
          queueIndexById.set(candidate.id, seq++);
        }
      }
    } else {
      for (const candidate of zoneItems) {
        if (candidate.consumed_at === null) {
          queueIndexById.set(candidate.id, seq++);
        }
      }
    }
  }

  const handleDragEnd = (event: DragEndEvent) => {
    const { active, over } = event;
    if (!over || active.id === over.id) return;
    void reorderZone(activeZone, String(active.id), String(over.id));
  };

  if (zoneItems.length === 0) {
    return (
      <div className="empty-state">
        <div>
          {searchQuery.trim()
            ? t.list.emptySearch
            : activeZone === "queue"
              ? t.list.emptyQueue
              : t.list.emptyPinned}
        </div>
        <div>
          {searchQuery.trim()
            ? t.list.emptySearchHint
            : activeZone === "queue"
              ? t.list.emptyQueueHint
              : t.list.emptyPinnedHint}
        </div>
      </div>
    );
  }

  return (
    <div className="clip-list-scroll">
      <DndContext
        sensors={sensors}
        collisionDetection={closestCenter}
        onDragEnd={handleDragEnd}
      >
        <SortableContext
          items={zoneItems.map((item) => item.id)}
          strategy={verticalListSortingStrategy}
        >
          {zoneItems.map((item, index) => (
            <ClipCard
              key={item.id}
              item={item}
              isSelected={selectedSet.has(item.id)}
              isFocused={focusedId === item.id}
              shortcutNumber={
                !isQueueMode && searchQuery.length === 0 && index < 9
                  ? index + 1
                  : undefined
              }
              queueNumber={queueIndexById.get(item.id)}
              isQueueMode={isQueueMode}
              onTriggerItem={onTriggerItem}
            />
          ))}
        </SortableContext>
      </DndContext>
    </div>
  );
}
