"use client"

import { useEffect, useMemo, useRef, useState } from "react"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { Badge } from "@/components/ui/badge"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useToast } from "@/hooks/use-toast"
import { apiClient } from "@/lib/api-client"
import { ChevronDown, ChevronRight, Loader2, MoreVertical, ScanLine } from "lucide-react"

type TransferOrder = {
  id: string
  status: string
  created_at: string
  assigned_qty_total?: number
  verified_qty_total?: number
  damaged_qty_total?: number
  wrong_store_qty_total?: number
  missing_qty_total?: number
}

type TransferItem = {
  id: string
  product_id: string
  assigned_qty: number
  verified_qty: number
  damaged_qty: number
  wrong_store_qty: number
  missing_qty: number
  last_verified_at?: string | null
  products?: {
    name?: string
    barcode?: string
    price?: number | string
    selling_price?: number | string
    sellingPrice?: number | string
    mrp?: number | string
    unit_price?: number | string
  }
}

type TransferOrderDetails = {
  id: string
  status: string
  items: TransferItem[]
}

type ScanRow = {
  id: string
  order_id: string
  transfer_item_id: string
  barcode: string
  product_name: string
  selling_price?: number | string
  quantity: number
  status: "pending" | "verified" | "damaged"
  entry_mode: "scan" | "manual"
}

type ScanLog = {
  order_id: string
  transfer_item_id: string
  product_name: string
  selling_price?: number | string
  barcode: string
  quantity: number
  entry_mode: "scan" | "manual"
  event_type: "verified" | "damaged"
  logged_at: string
}

type ItemEdit = {
  verified_qty: number
  damaged_qty: number
  wrong_store_qty: number
  damage_reason?: string
}

type InventoryFailure = {
  product_name: string
  barcode: string
  order_id: string
  message: string
  transfer_item_id?: string
}

interface Props {
  open: boolean
  onOpenChange: (open: boolean) => void
  onVerificationSaved?: () => void
  initialSelectedOrderId?: string
}

const AUTO_SCOPE = "__all"
const normalizeBarcode = (value: string) => value.trim().replace(/^0+/, "")

export default function TransferVerificationDialog({ open, onOpenChange, onVerificationSaved, initialSelectedOrderId }: Props) {
  const { toast } = useToast()
  const scanInputRef = useRef<HTMLInputElement | null>(null)
  const timerRefs = useRef<ReturnType<typeof setTimeout>[]>([])
  const inFlightDetailPromises = useRef<Map<string, Promise<TransferOrderDetails | null>>>(new Map())

  const [loadingOrders, setLoadingOrders] = useState(false)
  const [loadingOrderDetails, setLoadingOrderDetails] = useState(false)
  const [orders, setOrders] = useState<TransferOrder[]>([])
  const [sessionScopeOrderIds, setSessionScopeOrderIds] = useState<string[]>([])
  const [selectedOrderId, setSelectedOrderId] = useState<string>("")
  const [orderDetailsById, setOrderDetailsById] = useState<Record<string, TransferOrderDetails>>({})
  const [itemEditsByOrder, setItemEditsByOrder] = useState<Record<string, Record<string, ItemEdit>>>({})
  const [saving, setSaving] = useState(false)
  const [scanInput, setScanInput] = useState("")
  const [scanningBarcode, setScanningBarcode] = useState(false)
  const [scanRows, setScanRows] = useState<ScanRow[]>([])
  const [scanLogs, setScanLogs] = useState<ScanLog[]>([])
  const [activeViewTab, setActiveViewTab] = useState<"scan" | "history">("scan")
  const [touchedOrderIds, setTouchedOrderIds] = useState<string[]>([])
  const [confirmDamagedRowId, setConfirmDamagedRowId] = useState<string | null>(null)
  const [scanErrorDialog, setScanErrorDialog] = useState<{ title: string; description: string } | null>(null)
  const [removingRowIds, setRemovingRowIds] = useState<Set<string>>(new Set())
  const [inventoryFailures, setInventoryFailures] = useState<
    { product_name: string; barcode: string; order_id: string; message: string }[]
  >([])
  const [historyOrders, setHistoryOrders] = useState<
    (TransferOrderDetails & {
      verified_at?: string | null
      assigned_qty_total?: number
      verified_qty_total?: number
      damaged_qty_total?: number
      wrong_store_qty_total?: number
      missing_qty_total?: number
    })[]
  >([])
  const [loadingHistory, setLoadingHistory] = useState(false)
  const [ordersInitialLoaded, setOrdersInitialLoaded] = useState(false)
  const [historyInitialLoaded, setHistoryInitialLoaded] = useState(false)
  const [guidedScanAll, setGuidedScanAll] = useState(false)
  const [reconciling, setReconciling] = useState(false)
  const [refreshingAfterSave, setRefreshingAfterSave] = useState(false)
  const [lastReconcileSummary, setLastReconcileSummary] = useState<{
    at: string
    items_considered: number
    items_applied: number
    items_failed: number
    delta_applied_total: number
    results: {
      transfer_item_id: string | null
      product_id: string | null
      product_name: string
      delta: number
      success: boolean
      message?: string | null
    }[]
  } | null>(null)
  const [expandedHistoryOrderIds, setExpandedHistoryOrderIds] = useState<Record<string, boolean>>({})

  const clearAnimationTimers = () => {
    timerRefs.current.forEach((id) => clearTimeout(id))
    timerRefs.current = []
  }

  const clearSubmissionBuffers = () => {
    setScanRows([])
    setScanLogs([])
    setTouchedOrderIds([])
  }

  const createInitialEdits = (details: TransferOrderDetails): Record<string, ItemEdit> => {
    const initialEdits: Record<string, ItemEdit> = {}
    details.items.forEach((item) => {
      initialEdits[item.id] = {
        verified_qty: Number(item.verified_qty || 0),
        damaged_qty: Number(item.damaged_qty || 0),
        wrong_store_qty: Number(item.wrong_store_qty || 0),
        damage_reason: "",
      }
    })
    return initialEdits
  }

  const loadOrderDetails = async (orderId: string) => {
    const response = await apiClient(`/api/transfer-orders/${orderId}`)
    if (!response.ok) throw new Error(`Failed to fetch order ${orderId}`)
    return (await response.json()) as TransferOrderDetails
  }

  const ensureOrderDetails = async (orderId: string): Promise<TransferOrderDetails | null> => {
    if (!orderId) return null
    const cached = orderDetailsById[orderId]
    if (cached) return cached
    const inflight = inFlightDetailPromises.current.get(orderId)
    if (inflight) return inflight

    const promise = (async () => {
      setLoadingOrderDetails(true)
      try {
        const details = await loadOrderDetails(orderId)
        setOrderDetailsById((prev) => ({ ...prev, [details.id]: details }))
        setItemEditsByOrder((prev) => (prev[details.id] ? prev : { ...prev, [details.id]: createInitialEdits(details) }))
        return details
      } catch (error) {
        console.error("Error loading transfer order details:", orderId, error)
        return null
      } finally {
        setLoadingOrderDetails(false)
        inFlightDetailPromises.current.delete(orderId)
      }
    })()

    inFlightDetailPromises.current.set(orderId, promise)
    return promise
  }

  const loadOrders = async () => {
    setLoadingOrders(true)
    try {
      const response = await apiClient("/api/stores/current/transfer-orders")
      if (!response.ok) throw new Error("Failed to fetch transfer orders")
      const data = (await response.json()) as TransferOrder[]
      setOrders(data)
      setSessionScopeOrderIds(data.map((order) => order.id).filter(Boolean))
    } catch (error) {
      console.error("Error loading transfer orders:", error)
      toast({
        title: "Load Failed",
        description: "Could not fetch transfer orders.",
        variant: "destructive",
      })
    } finally {
      setLoadingOrders(false)
      setOrdersInitialLoaded(true)
    }
  }

  const loadHistoryOrders = async () => {
    setLoadingHistory(true)
    try {
      const response = await apiClient("/api/stores/current/transfer-orders/history")
      if (!response.ok) throw new Error("Failed to fetch transfer history")
      const data = (await response.json()) as TransferOrderDetails[]
      setHistoryOrders(data as any)
    } catch (error) {
      console.error("Error loading transfer history:", error)
      setHistoryOrders([])
    } finally {
      setLoadingHistory(false)
      setHistoryInitialLoaded(true)
    }
  }

  useEffect(() => {
    if (open) {
      setSelectedOrderId(initialSelectedOrderId || "")
      setSessionScopeOrderIds([])
      setOrderDetailsById({})
      setItemEditsByOrder({})
      setScanRows([])
      setScanLogs([])
      setTouchedOrderIds([])
      setScanInput("")
      setActiveViewTab("scan")
      setConfirmDamagedRowId(null)
      setGuidedScanAll(false)
      setRemovingRowIds(new Set())
      setInventoryFailures([])
      setHistoryOrders([])
      setExpandedHistoryOrderIds({})
      setOrdersInitialLoaded(false)
      setHistoryInitialLoaded(false)
      setLastReconcileSummary(null)
      setRefreshingAfterSave(false)
      inFlightDetailPromises.current.clear()
      clearAnimationTimers()
      loadOrders()
      loadHistoryOrders()
    }
    return () => {
      clearAnimationTimers()
    }
  }, [open, initialSelectedOrderId])

  useEffect(() => {
    if (!open || !selectedOrderId) return
    ensureOrderDetails(selectedOrderId)
  }, [open, selectedOrderId])

  // "All Orders" mode — preload details for every order once loaded
  useEffect(() => {
    if (!open || selectedOrderId || orders.length === 0) return
    orders.forEach((order) => {
      if (order.id) ensureOrderDetails(order.id)
    })
  }, [open, selectedOrderId, orders])

  useEffect(() => {
    if (!open) return
    const focusTimer = setTimeout(() => {
      scanInputRef.current?.focus()
    }, 120)
    return () => clearTimeout(focusTimer)
  }, [open, loadingOrderDetails])

  const selectedOrderIds = useMemo(() => {
    if (selectedOrderId) return [selectedOrderId]
    return Object.keys(orderDetailsById)
  }, [selectedOrderId, orderDetailsById])

  const findMatchingItem = (
    enteredBarcode: string,
  ): { match: { orderId: string; item: TransferItem } | null; alreadyProcessed: boolean; alreadyOrderId?: string } => {
    const normalized = normalizeBarcode(enteredBarcode)
    const matches: { orderId: string; item: TransferItem }[] = []

    selectedOrderIds.forEach((orderId) => {
      const details = orderDetailsById[orderId]
      if (!details) return

      details.items.forEach((item) => {
        const barcodes = (item.products?.barcode || "")
          .split(",")
          .map((code) => normalizeBarcode(code))
          .filter(Boolean)
        if (barcodes.includes(normalized)) {
          matches.push({ orderId, item })
        }
      })
    })

    const pendingMatches = matches.filter(({ orderId, item }) => {
      const edit = itemEditsByOrder[orderId]?.[item.id]
      const assigned = Number(item.assigned_qty || 0)
      const verified = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
      const damaged = Number(edit?.damaged_qty ?? item.damaged_qty ?? 0)
      const wrong = Number(edit?.wrong_store_qty ?? item.wrong_store_qty ?? 0)
      const processed = verified + damaged + wrong
      return processed < assigned
    })

    if (pendingMatches.length === 0) {
      return {
        match: null,
        alreadyProcessed: matches.length > 0,
        alreadyOrderId: matches[0]?.orderId,
      }
    }
    if (pendingMatches.length === 1) return { match: pendingMatches[0], alreadyProcessed: false }

    // If the same barcode exists in multiple orders, auto-pick oldest order first.
    const orderPriority = new Map(
      [...orders]
        .sort((a, b) => new Date(a.created_at || 0).getTime() - new Date(b.created_at || 0).getTime())
        .map((order, idx) => [order.id, idx]),
    )

    const picked = [...pendingMatches].sort((a, b) => {
      const aPriority = orderPriority.get(a.orderId) ?? Number.MAX_SAFE_INTEGER
      const bPriority = orderPriority.get(b.orderId) ?? Number.MAX_SAFE_INTEGER
      return aPriority - bPriority
    })[0]
    return { match: picked, alreadyProcessed: false }
  }

  const findMatchInDetails = (
    enteredBarcode: string,
    details: TransferOrderDetails,
  ): { match: TransferItem | null; alreadyProcessed: boolean; alreadyOrderId?: string } => {
    const normalized = normalizeBarcode(enteredBarcode)
    const matches: TransferItem[] = []
    details.items.forEach((item) => {
      const barcodes = (item.products?.barcode || "")
        .split(",")
        .map((code) => normalizeBarcode(code))
        .filter(Boolean)
      if (barcodes.includes(normalized)) {
        matches.push(item)
      }
    })

    if (matches.length === 0) return { match: null, alreadyProcessed: false }

    const orderId = details.id
    const pending = matches.filter((item) => {
      const edit = itemEditsByOrder[orderId]?.[item.id]
      const assigned = Number(item.assigned_qty || 0)
      const verified = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
      const damaged = Number(edit?.damaged_qty ?? item.damaged_qty ?? 0)
      const wrong = Number(edit?.wrong_store_qty ?? item.wrong_store_qty ?? 0)
      return verified + damaged + wrong < assigned
    })

    if (pending.length === 0) return { match: null, alreadyProcessed: true, alreadyOrderId: details.id }
    return { match: pending[0], alreadyProcessed: false }
  }

  const scheduleStatusToVerified = (rowId: string) => {
    const timerId = setTimeout(() => {
      setScanRows((prev) => prev.map((row) => (row.id === rowId && row.status === "pending" ? { ...row, status: "verified" } : row)))
    }, 700)
    timerRefs.current.push(timerId)
  }

  const incrementVerified = (orderId: string, item: TransferItem, barcode: string, entryMode: "scan" | "manual") => {
    const itemBarcodes = (item.products?.barcode || "")
      .split(",")
      .map((code) => normalizeBarcode(code))
      .filter(Boolean)
    if (itemBarcodes.length === 0) {
      setScanErrorDialog({
        title: "Barcode Missing",
        description: "This product has no barcode mapped. Contact admin and map the barcode before scanning.",
      })
      return
    }

    let didUpdate = false
    setItemEditsByOrder((prev) => {
      const orderEdits = prev[orderId] || {}
      const current = orderEdits[item.id] || {
        verified_qty: Number(item.verified_qty || 0),
        damaged_qty: Number(item.damaged_qty || 0),
        wrong_store_qty: Number(item.wrong_store_qty || 0),
        damage_reason: "",
      }
      const assigned = Number(item.assigned_qty || 0)
      const processed = (current.verified_qty || 0) + (current.damaged_qty || 0) + (current.wrong_store_qty || 0)
      if (processed >= assigned) {
        return prev
      }

      didUpdate = true
      return {
        ...prev,
        [orderId]: {
          ...orderEdits,
          [item.id]: {
            ...current,
            verified_qty: current.verified_qty + 1,
          },
        },
      }
    })

    if (!didUpdate) {
      const displayBarcode = (item.products?.barcode || barcode).split(",")[0]?.trim() || barcode
      setScanErrorDialog({
        title: "Already Verified",
        description: `The product with ${displayBarcode} is already verified from the order ${orderId}.`,
      })
      return
    }

    const rowId = `verified-${orderId}-${item.id}`
    setScanRows((prev) => {
      const existingIndex = prev.findIndex((row) => row.id === rowId)
      if (existingIndex >= 0) {
        const next = [...prev]
        next[existingIndex] = {
          ...next[existingIndex],
          quantity: next[existingIndex].quantity + 1,
          selling_price: getItemPrice(item) as number | string | undefined,
          status: "pending",
          entry_mode: entryMode,
          barcode: item.products?.barcode || barcode,
        }
        return next
      }
      return [
        {
          id: rowId,
          order_id: orderId,
          transfer_item_id: item.id,
          barcode: item.products?.barcode || barcode,
          product_name: item.products?.name || item.product_id,
          selling_price: getItemPrice(item) as number | string | undefined,
          quantity: 1,
          status: "pending",
          entry_mode: entryMode,
        },
        ...prev,
      ]
    })

    setScanLogs((prev) => [
      ...prev,
      {
        order_id: orderId,
        transfer_item_id: item.id,
        product_name: item.products?.name || item.product_id,
        selling_price: getItemPrice(item) as number | string | undefined,
        barcode,
        quantity: 1,
        entry_mode: entryMode,
        event_type: "verified",
        logged_at: new Date().toISOString(),
      },
    ])

    setTouchedOrderIds((prev) => (prev.includes(orderId) ? prev : [...prev, orderId]))
    scheduleStatusToVerified(rowId)
  }

  type BarcodeLookup =
    | { kind: "pending"; orderId: string; itemId: string; barcodeStatus: any }
    | { kind: "already_verified"; orderId: string; barcodeStatus: any }
    | { kind: "not_found" }
    | { kind: "error" }

  // orderId "" = ask the server to search every order of this store in one request
  const lookupBarcodeForOrder = async (entered: string, orderId: string): Promise<BarcodeLookup> => {
    try {
      const queryParts = [`barcode=${encodeURIComponent(entered)}`]
      if (orderId) queryParts.push(`order_id=${encodeURIComponent(orderId)}`)
      const barcodeResponse = await apiClient(
        `/api/stores/current/transfer-orders/barcode-status?${queryParts.join("&")}`,
      )
      if (!barcodeResponse.ok) return { kind: "error" }

      const barcodeStatus = await barcodeResponse.json()
      if (barcodeStatus?.already_verified) {
        return { kind: "already_verified", orderId: String(barcodeStatus?.order_id || orderId), barcodeStatus }
      }
      if (!barcodeStatus?.found || !barcodeStatus?.order_id) {
        return { kind: "not_found" }
      }
      return {
        kind: "pending",
        orderId: String(barcodeStatus.order_id),
        itemId: String(barcodeStatus?.item_id || ""),
        barcodeStatus,
      }
    } catch {
      return { kind: "error" }
    }
  }

  const showAlreadyVerifiedDialog = (entered: string, orderId: string, status: any) => {
    const inventoryMissing = !!status?.inventory_missing
    const assignedQty = Number(status?.assigned_qty ?? 0)
    const verifiedQty = Number(status?.verified_qty ?? 0)
    const damagedQty = Number(status?.damaged_qty ?? 0)
    const wrongQty = Number(status?.wrong_store_qty ?? 0)
    setScanInput("")
    setScanErrorDialog({
      title: inventoryMissing ? "Verified But Missing In Inventory" : "Already Verified",
      description: inventoryMissing
        ? `The product with ${entered} is verified in order ${orderId}, but missing in store inventory. Click "Reconcile Inventory".`
        : `The product with ${entered} is already verified from the order ${orderId} (Assigned ${assignedQty}, Verified ${verifiedQty}, Damaged ${damagedQty}, Wrong ${wrongQty}).`,
    })
  }

  const applyPendingMatch = async (
    entered: string,
    pending: { orderId: string; itemId: string },
    entryMode: "scan" | "manual",
  ): Promise<"verified" | "already_verified" | "not_found" | "error"> => {
    const details = await ensureOrderDetails(pending.orderId)
    if (!details) {
      setScanInput("")
      setScanErrorDialog({
        title: "Order Load Failed",
        description: `Could not load the transfer order details for order ${pending.orderId}.`,
      })
      return "error"
    }

    let matchedItem = pending.itemId
      ? (details.items || []).find((item) => String(item.id) === pending.itemId) || null
      : null

    if (!matchedItem) {
      const resolved = findMatchInDetails(entered, details)
      if (resolved.alreadyProcessed) {
        setScanInput("")
        setScanErrorDialog({
          title: "Already Verified",
          description: `The product with ${entered} is already verified from the order ${pending.orderId}.`,
        })
        return "already_verified"
      }
      matchedItem = resolved.match
    }

    if (!matchedItem) return "not_found"

    incrementVerified(pending.orderId, matchedItem, entered, entryMode)
    setScanInput("")
    scanInputRef.current?.focus()
    return "verified"
  }

  const handleBarcodeSubmit = async (entryMode: "scan" | "manual") => {
    const entered = scanInput.trim()
    if (!entered) return

    setScanningBarcode(true)
    try {
      // Single order selected — validate against that one order
      if (selectedOrderId) {
        const lookup = await lookupBarcodeForOrder(entered, selectedOrderId)
        if (lookup.kind === "already_verified") {
          showAlreadyVerifiedDialog(entered, lookup.orderId, lookup.barcodeStatus)
          return
        }
        if (lookup.kind === "pending") {
          const result = await applyPendingMatch(entered, { orderId: lookup.orderId, itemId: lookup.itemId }, entryMode)
          if (result === "not_found") {
            setScanInput("")
            setScanErrorDialog({
              title: "Wrong Stock",
              description: "This barcode does not belong to the selected transfer order.",
            })
          }
          return
        }
        if (lookup.kind === "not_found") {
          setScanInput("")
          setScanErrorDialog({
            title: "Wrong Stock",
            description: "This barcode does not belong to the selected transfer order.",
          })
          return
        }
        toast({
          title: "Scan Validation Failed",
          description: "Could not validate this barcode with server. Please try again.",
          variant: "destructive",
        })
        return
      }

      // "All Orders" mode — one request; the server searches every order of this store.
      // (It used to send one request per order: 30 open orders = 30 requests per scan.)
      const orderIds = sessionScopeOrderIds.length > 0 ? sessionScopeOrderIds : orders.map((o) => o.id).filter(Boolean)
      const inScope = new Set(orderIds)
      const combined = await lookupBarcodeForOrder(entered, "")
      let lookups: { orderId: string; lookup: BarcodeLookup }[] = [{ orderId: "", lookup: combined }]
      if (combined.kind === "pending" && !inScope.has(combined.orderId)) {
        // Rare: the server's match is in an order outside this screen's list — check this list one by one.
        lookups = await Promise.all(
          orderIds.map(async (orderId) => ({ orderId, lookup: await lookupBarcodeForOrder(entered, orderId) })),
        )
      }

      // Prefer a pending match over already_verified / errors. If multiple pending, pick the first.
      const pending = lookups.find((entry) => entry.lookup.kind === "pending")
      if (pending && pending.lookup.kind === "pending") {
        await applyPendingMatch(
          entered,
          { orderId: pending.lookup.orderId, itemId: pending.lookup.itemId },
          entryMode,
        )
        return
      }

      const alreadyVerified = lookups.find((entry) => entry.lookup.kind === "already_verified")
      if (alreadyVerified && alreadyVerified.lookup.kind === "already_verified") {
        showAlreadyVerifiedDialog(entered, alreadyVerified.lookup.orderId, alreadyVerified.lookup.barcodeStatus)
        return
      }

      const hasError = lookups.some((entry) => entry.lookup.kind === "error")
      if (hasError) {
        toast({
          title: "Scan Validation Failed",
          description: "Could not validate this barcode with server. Please try again.",
          variant: "destructive",
        })
      } else {
        setScanInput("")
        setScanErrorDialog({
          title: "Wrong Stock",
          description: "This barcode does not belong to any of your active transfer orders.",
        })
      }
    } finally {
      setScanningBarcode(false)
      setTimeout(() => scanInputRef.current?.focus(), 80)
    }
  }

  const openDamagedConfirm = (rowId: string) => {
    setConfirmDamagedRowId(rowId)
  }

  const confirmDamagedProduct = () => {
    if (!confirmDamagedRowId) return

    const row = scanRows.find((entry) => entry.id === confirmDamagedRowId)
    if (!row || row.quantity <= 0 || row.status === "damaged") {
      setConfirmDamagedRowId(null)
      return
    }

    const details = orderDetailsById[row.order_id]
    const item = details?.items.find((entry) => entry.id === row.transfer_item_id)
    if (!details || !item) {
      setConfirmDamagedRowId(null)
      return
    }

    setItemEditsByOrder((prev) => {
      const orderEdits = prev[row.order_id] || {}
      const current = orderEdits[item.id] || {
        verified_qty: Number(item.verified_qty || 0),
        damaged_qty: Number(item.damaged_qty || 0),
        wrong_store_qty: Number(item.wrong_store_qty || 0),
        damage_reason: "",
      }
      return {
        ...prev,
        [row.order_id]: {
          ...orderEdits,
          [item.id]: {
            ...current,
            verified_qty: Math.max(0, current.verified_qty - 1),
            damaged_qty: current.damaged_qty + 1,
            damage_reason: "Marked damaged during receive scan",
          },
        },
      }
    })

    setScanRows((prev) => {
      const nextRows = prev
        .map((entry) =>
          entry.id === confirmDamagedRowId
            ? { ...entry, quantity: Math.max(0, entry.quantity - 1) }
            : entry,
        )
        .filter((entry) => entry.quantity > 0)

      const damagedRowId = `damaged-${row.order_id}-${row.transfer_item_id}`
      const damagedIndex = nextRows.findIndex((entry) => entry.id === damagedRowId)
      if (damagedIndex >= 0) {
        nextRows[damagedIndex] = {
          ...nextRows[damagedIndex],
          quantity: nextRows[damagedIndex].quantity + 1,
          status: "damaged",
        }
      } else {
        nextRows.unshift({
          id: damagedRowId,
          order_id: row.order_id,
          transfer_item_id: row.transfer_item_id,
          barcode: row.barcode,
          product_name: row.product_name,
          quantity: 1,
          status: "damaged",
          entry_mode: row.entry_mode,
        })
      }
      return nextRows
    })

    setScanLogs((prev) => [
      ...prev,
      {
        order_id: row.order_id,
        transfer_item_id: row.transfer_item_id,
        product_name: row.product_name,
        selling_price: row.selling_price,
        barcode: row.barcode,
        quantity: 1,
        entry_mode: row.entry_mode,
        event_type: "damaged",
        logged_at: new Date().toISOString(),
      },
    ])

    setTouchedOrderIds((prev) => (prev.includes(row.order_id) ? prev : [...prev, row.order_id]))
    setConfirmDamagedRowId(null)
  }

  const getStatusBadge = (status: ScanRow["status"]) => {
    if (status === "pending") {
      return (
        <Badge variant="secondary" className="gap-1">
          <Loader2 className="h-3 w-3 animate-spin" />
          Pending...
        </Badge>
      )
    }
    if (status === "damaged") {
      return <Badge variant="destructive">Damaged</Badge>
    }
    return <Badge className="bg-green-600 hover:bg-green-600">Verified</Badge>
  }

  // Stagger the fade so users see rows leaving one-by-one, but cap the total
  // duration: once we exceed MAX_TOTAL_STAGGER_MS the remaining rows fade in
  // parallel so a 30-row save isn't a 6-second wait.
  const FADE_OUT_MS = 360
  const MAX_TOTAL_STAGGER_MS = 1200

  const animateRemoveScanRows = (rowIdsToRemove: string[]) => {
    if (!rowIdsToRemove.length) return
    const count = rowIdsToRemove.length
    const perRowStagger = count > 1 ? Math.min(220, Math.floor(MAX_TOTAL_STAGGER_MS / (count - 1))) : 0
    rowIdsToRemove.forEach((rowId, index) => {
      const fadeDelay = index * perRowStagger
      const fadeTimer = setTimeout(() => {
        setRemovingRowIds((prev) => {
          const next = new Set(prev)
          next.add(rowId)
          return next
        })
      }, fadeDelay)
      timerRefs.current.push(fadeTimer)

      const removeTimer = setTimeout(() => {
        setScanRows((prev) => prev.filter((row) => row.id !== rowId))
        setRemovingRowIds((prev) => {
          const next = new Set(prev)
          next.delete(rowId)
          return next
        })
      }, fadeDelay + FADE_OUT_MS)
      timerRefs.current.push(removeTimer)
    })
  }

  const animateRemoveScanRowsAsync = async (rowIdsToRemove: string[]) => {
    if (!rowIdsToRemove.length) return
    animateRemoveScanRows(rowIdsToRemove)
    const count = rowIdsToRemove.length
    const perRowStagger = count > 1 ? Math.min(220, Math.floor(MAX_TOTAL_STAGGER_MS / (count - 1))) : 0
    const totalDurationMs = (count - 1) * perRowStagger + FADE_OUT_MS + 40
    await new Promise((resolve) => setTimeout(resolve, totalDurationMs))
  }

  const collectInventoryFailures = (
    batchResult: any,
  ): InventoryFailure[] => {
    const failures: InventoryFailure[] = []
    const results = Array.isArray(batchResult?.results) ? batchResult.results : []
    results.forEach((row: any) => {
      const orderId = String(row?.order_id || "")
      const inventoryResults = Array.isArray(row?.inventory_results) ? row.inventory_results : []
      inventoryResults.forEach((entry: any) => {
        if (entry?.success) return
        const transferItemId = entry?.transfer_item_id || entry?.item_id
        const details = orderDetailsById[orderId]
        const item = details?.items.find((it) => it.id === transferItemId)
        const productName = item?.products?.name || entry?.product_name || entry?.product_id || "Unknown product"
        const barcode = (item?.products?.barcode || entry?.barcode || "").split(",")[0]?.trim() || "N/A"
        failures.push({
          product_name: productName,
          barcode,
          order_id: orderId,
          message: entry?.message || "Failed to add to store inventory.",
          transfer_item_id: transferItemId ? String(transferItemId) : undefined,
        })
      })
    })
    return failures
  }

  const collectFailedOrderIdsFromBatchResult = (batchResult: any): string[] => {
    const ids = new Set<string>()
    const results = Array.isArray(batchResult?.results) ? batchResult.results : []
    results.forEach((row: any) => {
      const orderId = String(row?.order_id || "").trim()
      if (!orderId) return
      const status = String(row?.status || "").toLowerCase()
      const explicitlyFailed = row?.success === false || status === "failed" || status === "error"
      if (explicitlyFailed) ids.add(orderId)
    })
    const failedOrders = Array.isArray(batchResult?.failed_orders) ? batchResult.failed_orders : []
    failedOrders.forEach((value: any) => {
      const orderId = String(value || "").trim()
      if (orderId) ids.add(orderId)
    })
    return [...ids]
  }

  const normalizeScanBarcode = (barcodeValue: string) => normalizeBarcode((barcodeValue || "").split(",")[0] || "")

  const isUnavailableBarcode = (barcodeValue: string) => {
    const normalized = normalizeScanBarcode(barcodeValue)
    return !normalized || normalized === "n/a" || normalized === "na"
  }

  const buildEditsFromRows = (rows: ScanRow[], detailsById: Record<string, TransferOrderDetails>) => {
    const next: Record<string, Record<string, ItemEdit>> = {}
    Object.values(detailsById).forEach((details) => {
      next[details.id] = createInitialEdits(details)
    })

    rows.forEach((row) => {
      const orderEdits = next[row.order_id]
      const edit = orderEdits?.[row.transfer_item_id]
      if (!orderEdits || !edit) return
      if (row.status === "damaged") {
        edit.damaged_qty += row.quantity
      } else {
        edit.verified_qty += row.quantity
      }
    })
    return next
  }

  const resolveProductNameForItem = (transferItemId: string | null, productId: string | null): string => {
    const nameFromItem = (it: TransferItem | undefined): string | undefined => it?.products?.name
    if (transferItemId) {
      for (const details of Object.values(orderDetailsById)) {
        const hit = details?.items?.find((it) => it.id === transferItemId)
        const name = nameFromItem(hit)
        if (name) return name
      }
      for (const order of historyOrders) {
        const hit = order?.items?.find((it) => it.id === transferItemId)
        const name = nameFromItem(hit)
        if (name) return name
      }
    }
    if (productId) {
      for (const details of Object.values(orderDetailsById)) {
        const hit = details?.items?.find((it) => it.product_id === productId)
        const name = nameFromItem(hit)
        if (name) return name
      }
      for (const order of historyOrders) {
        const hit = order?.items?.find((it) => it.product_id === productId)
        const name = nameFromItem(hit)
        if (name) return name
      }
    }
    return productId || "Unknown product"
  }

  const handleReconcileInventory = async () => {
    if (reconciling) return
    setReconciling(true)
    try {
      const response = await apiClient("/api/stores/current/transfer-orders/reconcile-inventory", {
        method: "POST",
        body: JSON.stringify({ repair_missing_inventory_rows: true }),
      })
      if (!response.ok && response.status !== 207) throw new Error("Reconcile request failed")
      const data = await response.json().catch(() => ({} as any))

      const considered = Number(data?.items_considered ?? 0)
      const applied = Number(data?.items_applied ?? 0)
      const failed = Number(data?.items_failed ?? 0)
      const deltaTotal = Number(data?.delta_applied_total ?? 0)
      const rawResults: any[] = Array.isArray(data?.results) ? data.results : []

      const enrichedResults = rawResults.map((r) => ({
        transfer_item_id: r?.transfer_item_id ?? null,
        product_id: r?.product_id ?? null,
        product_name: resolveProductNameForItem(r?.transfer_item_id ?? null, r?.product_id ?? null),
        delta: Number(r?.delta ?? 0),
        success: !!r?.success,
        message: r?.message ?? null,
      }))

      setLastReconcileSummary({
        at: new Date().toISOString(),
        items_considered: considered,
        items_applied: applied,
        items_failed: failed,
        delta_applied_total: deltaTotal,
        results: enrichedResults,
      })

      if (considered === 0) {
        toast({
          title: "Nothing to Reconcile",
          description: "Store inventory is already in sync with verified items.",
        })
      } else if (failed === 0) {
        toast({
          title: "Reconcile Complete",
          description: `Reconciled ${applied} item${applied === 1 ? "" : "s"} • ${deltaTotal} unit${deltaTotal === 1 ? "" : "s"} pushed to inventory.`,
        })
      } else {
        toast({
          title: "Reconcile Completed With Failures",
          description: `${applied} applied • ${failed} failed. See details below.`,
          variant: "destructive",
        })
      }

      const failures = enrichedResults.filter((r) => !r.success)
      if (failures.length > 0) {
        setInventoryFailures(
          failures.map((f) => ({
            product_name: f.product_name,
            barcode: "-",
            order_id: f.transfer_item_id || "-",
            message: f.message || "Inventory write failed",
          })),
        )
      }

      await loadOrders()
      await loadHistoryOrders()
    } catch (error) {
      console.error("Reconcile inventory failed:", error)
      toast({
        title: "Reconcile Failed",
        description: "Could not reconcile store inventory. Please try again.",
        variant: "destructive",
      })
    } finally {
      setReconciling(false)
    }
  }

  const refreshDialogData = async () => {
    // Soft refresh: do NOT flip ordersInitialLoaded / historyInitialLoaded back to
    // false (those drive the first-open blocking overlay). Use refreshingAfterSave
    // for a lightweight in-place indicator instead.
    const selectedId = selectedOrderId
    setRefreshingAfterSave(true)
    setOrderDetailsById({})
    setItemEditsByOrder({})
    setSessionScopeOrderIds([])
    inFlightDetailPromises.current.clear()
    try {
      await Promise.all([loadOrders(), loadHistoryOrders()])
      if (selectedId) {
        try {
          const details = await loadOrderDetails(selectedId)
          setOrderDetailsById((prev) => ({ ...prev, [details.id]: details }))
          setItemEditsByOrder((prev) => ({ ...prev, [details.id]: createInitialEdits(details) }))
        } catch (error) {
          console.error("Error refreshing selected transfer order details:", selectedId, error)
        }
      }
    } finally {
      setRefreshingAfterSave(false)
    }
  }

  const finalizeAfterSave = async ({
    closeOnSuccess,
    inventoryFailuresList,
    failedOrderIds = [],
    keepFailedRows = false,
  }: {
    closeOnSuccess: boolean
    inventoryFailuresList: InventoryFailure[]
    failedOrderIds?: string[]
    keepFailedRows?: boolean
  }) => {
    setInventoryFailures(inventoryFailuresList)
    if (closeOnSuccess) {
      clearSubmissionBuffers()
      setRemovingRowIds(new Set())
      setScanInput("")
      setActiveViewTab("scan")
      setLastReconcileSummary(null)
      onOpenChange(false)
      return
    }

    const snapshotRows = [...scanRows]
    const failedOrderSet = new Set(failedOrderIds.map((id) => String(id || "").trim()).filter(Boolean))
    const markersPresent = failedOrderSet.size > 0 || inventoryFailuresList.length > 0

    if (keepFailedRows && markersPresent) {
      const rowsToKeep = snapshotRows.filter((row) => {
        if (failedOrderSet.has(row.order_id)) return true
        return inventoryFailuresList.some((failure) => {
          if (failure.order_id !== row.order_id) return false
          if (failure.transfer_item_id && failure.transfer_item_id === row.transfer_item_id) return true
          const rowBarcode = normalizeScanBarcode(row.barcode)
          const failureBarcode = normalizeScanBarcode(failure.barcode)
          if (!isUnavailableBarcode(failure.barcode) && failureBarcode === rowBarcode) return true
          if (!failure.transfer_item_id && isUnavailableBarcode(failure.barcode)) return true
          return false
        })
      })

      // Defensive fallback: if backend reports partial failure but no row mapping is possible,
      // reset the session and refresh from server truth to avoid stale count/product state.
      if (rowsToKeep.length === 0) {
        await animateRemoveScanRowsAsync(snapshotRows.map((row) => row.id))
        clearSubmissionBuffers()
        setRemovingRowIds(new Set())
        setScanInput("")
        setActiveViewTab("scan")
        setLastReconcileSummary(null)
        await refreshDialogData()
        return
      }

      const keepRowIdSet = new Set(rowsToKeep.map((row) => row.id))
      const rowsToAnimate = snapshotRows.filter((row) => !keepRowIdSet.has(row.id)).map((row) => row.id)
      await animateRemoveScanRowsAsync(rowsToAnimate)

      const remainingOrderItemKeySet = new Set(rowsToKeep.map((row) => `${row.order_id}::${row.transfer_item_id}`))
      const remainingOrderIds = [...new Set(rowsToKeep.map((row) => row.order_id))]

      const refreshedOrdersResponse = await apiClient("/api/stores/current/transfer-orders")
      if (refreshedOrdersResponse.ok) {
        const refreshedOrders = (await refreshedOrdersResponse.json()) as TransferOrder[]
        setOrders(refreshedOrders)
        setSessionScopeOrderIds(refreshedOrders.map((order) => order.id).filter(Boolean))
      }

      const refreshedHistoryResponse = await apiClient("/api/stores/current/transfer-orders/history")
      if (refreshedHistoryResponse.ok) {
        const refreshedHistory = (await refreshedHistoryResponse.json()) as TransferOrderDetails[]
        setHistoryOrders(refreshedHistory as any)
      }

      const refreshedDetailsById: Record<string, TransferOrderDetails> = {}
      for (const orderId of remainingOrderIds) {
        try {
          const details = await loadOrderDetails(orderId)
          refreshedDetailsById[details.id] = details
        } catch (error) {
          console.error("Error refreshing failed order details:", orderId, error)
        }
      }

      setScanRows(rowsToKeep)
      setScanLogs((prev) => prev.filter((log) => remainingOrderItemKeySet.has(`${log.order_id}::${log.transfer_item_id}`)))
      setTouchedOrderIds(remainingOrderIds)
      if (Object.keys(refreshedDetailsById).length > 0) {
        setOrderDetailsById((prev) => ({ ...prev, ...refreshedDetailsById }))
        setItemEditsByOrder((prev) => ({ ...prev, ...buildEditsFromRows(rowsToKeep, refreshedDetailsById) }))
      }
      setRemovingRowIds(new Set())
      setScanInput("")
      setActiveViewTab("scan")
      setLastReconcileSummary(null)
      return
    }

    await animateRemoveScanRowsAsync(snapshotRows.map((row) => row.id))
    clearSubmissionBuffers()
    setRemovingRowIds(new Set())
    setScanInput("")
    setActiveViewTab("scan")
    setLastReconcileSummary(null)
    await refreshDialogData()
  }

  // Apply per-item updates from a successful verify-batch response directly to
  // local state. This is the fast path: no refetch, no overlay, no waiting for
  // network round-trips. The server already returned the new verified_qty /
  // damaged_qty / wrong_store_qty / applied_verified_qty for each touched item.
  const applyBatchUpdatesLocally = (batchResult: any) => {
    const results: any[] = Array.isArray(batchResult?.results) ? batchResult.results : []
    if (!results.length) return

    setOrderDetailsById((prev) => {
      const next = { ...prev }
      for (const row of results) {
        const orderId = row?.order_id
        if (!orderId) continue
        const current = next[orderId]
        if (!current) continue
        const updatedItems: any[] = Array.isArray(row?.updated_items) ? row.updated_items : []
        if (!updatedItems.length) continue
        const patchById = new Map<string, any>()
        for (const ui of updatedItems) {
          if (ui?.item_id) patchById.set(String(ui.item_id), ui)
        }
        next[orderId] = {
          ...current,
          items: current.items.map((item) => {
            const patch = patchById.get(String(item.id))
            if (!patch) return item
            return {
              ...item,
              verified_qty: Number(patch.verified_qty ?? item.verified_qty ?? 0),
              damaged_qty: Number(patch.damaged_qty ?? item.damaged_qty ?? 0),
              wrong_store_qty: Number(patch.wrong_store_qty ?? item.wrong_store_qty ?? 0),
              last_verified_at: patch.updated_at ?? item.last_verified_at ?? null,
            }
          }),
        }
      }
      return next
    })

    setItemEditsByOrder((prev) => {
      const next = { ...prev }
      for (const row of results) {
        const orderId = row?.order_id
        if (!orderId) continue
        const updatedItems: any[] = Array.isArray(row?.updated_items) ? row.updated_items : []
        if (!updatedItems.length) continue
        const orderEdits = { ...(next[orderId] || {}) }
        for (const ui of updatedItems) {
          const id = ui?.item_id
          if (!id) continue
          orderEdits[id] = {
            verified_qty: Number(ui.verified_qty ?? 0),
            damaged_qty: Number(ui.damaged_qty ?? 0),
            wrong_store_qty: Number(ui.wrong_store_qty ?? 0),
            damage_reason: "",
          }
        }
        next[orderId] = orderEdits
      }
      return next
    })
  }

  // Lightweight finalize for the all-success path: patch local state from the
  // batch response, animate rows out, clear scan buffers — no refetch.
  const finalizeAfterSuccessFast = (batchResult: any, inventoryFailuresList: InventoryFailure[]) => {
    setInventoryFailures(inventoryFailuresList)
    applyBatchUpdatesLocally(batchResult)

    // Clear logs / touched orders immediately. Don't clear scanRows here — the
    // animation removes each row from scanRows itself as it fades, so we get a
    // visible fade-out instead of an instant pop. Verified-count badge resets
    // to 0 immediately because itemEditsByOrder was just patched above.
    setScanLogs([])
    setTouchedOrderIds([])
    setScanInput("")
    setLastReconcileSummary(null)

    const snapshotRowIds = scanRows.map((row) => row.id)
    if (snapshotRowIds.length) {
      void animateRemoveScanRowsAsync(snapshotRowIds).then(() => {
        setRemovingRowIds(new Set())
      })
    }

    // Refresh the active orders list in the background so the order-scope
    // dropdown reflects status changes (e.g. order moved to "verified"). No
    // overlay, no blocking — failure is silently ignored.
    void loadOrders().catch(() => {})
  }

  const handleSubmit = async ({ closeOnSuccess = true, silentSuccess = false }: { closeOnSuccess?: boolean; silentSuccess?: boolean } = {}) => {
    const orderIdsToSubmit = selectedOrderId
      ? touchedOrderIds.includes(selectedOrderId)
        ? [selectedOrderId]
        : []
      : touchedOrderIds

    if (!orderIdsToSubmit.length) {
      if (!silentSuccess) {
        toast({
          title: "Nothing to Submit",
          description: "Scan at least one product before submitting verification.",
        })
      }
      return
    }

    const verificationSessionId =
      typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
        ? crypto.randomUUID()
        : `ver-${Date.now()}`

    setSaving(true)
    setInventoryFailures([])
    const failures: { orderId: string; message: string }[] = []
    const verifications: {
      order_id: string
      items: {
        transfer_item_id: string
        product_id: string
        verified_qty: number
        damaged_qty: number
        wrong_store_qty: number
        damage_reason?: string
      }[]
      scans: {
        transfer_item_id: string
        barcode: string
        quantity: number
        entry_mode: "scan" | "manual"
        event_type: "verified" | "damaged"
      }[]
    }[] = []

    try {
      for (const orderId of orderIdsToSubmit) {
        const details = orderDetailsById[orderId]
        if (!details) {
          failures.push({ orderId, message: "Order details not loaded" })
          continue
        }

        const orderEdits = itemEditsByOrder[orderId] || {}
        const payloadItems = details.items.map((item) => {
          const edit = orderEdits[item.id] || {
            verified_qty: Number(item.verified_qty || 0),
            damaged_qty: Number(item.damaged_qty || 0),
            wrong_store_qty: Number(item.wrong_store_qty || 0),
            damage_reason: "",
          }
          return {
            transfer_item_id: item.id,
            product_id: item.product_id,
            verified_qty: edit.verified_qty,
            damaged_qty: edit.damaged_qty,
            wrong_store_qty: edit.wrong_store_qty,
            damage_reason: edit.damage_reason,
          }
        })

        const payloadScans = scanLogs
          .filter((scan) => scan.order_id === orderId)
          .map(({ transfer_item_id, barcode, quantity, entry_mode, event_type }) => ({
            transfer_item_id,
            barcode,
            quantity,
            entry_mode,
            event_type,
          }))

        verifications.push({
          order_id: orderId,
          items: payloadItems,
          scans: payloadScans,
        })
      }

      if (!verifications.length) {
        toast({
          title: "Save Failed",
          description: failures[0]?.message || "Could not prepare verification payload.",
          variant: "destructive",
        })
        return
      }

      // Prefer batch endpoint; fallback to legacy per-order endpoint for older backend.
      let usedLegacyFallback = false
      let successCount = 0
      try {
        const batchResponse = await apiClient(`/api/transfer-orders/verify-batch`, {
          method: "POST",
          body: JSON.stringify({
            verification_session_id: verificationSessionId,
            verifications,
          }),
        })

        if (!batchResponse.ok && batchResponse.status !== 404 && batchResponse.status !== 405) {
          const errorPayload = await batchResponse.json().catch(() => ({}))
          throw new Error(errorPayload?.message || "Batch verification failed")
        }

        if (batchResponse.ok) {
          const batchResult = await batchResponse.json().catch(() => null)
          successCount = Number(batchResult?.success_count || 0)
          const failedCount = Number(batchResult?.failed_count || 0)
          const queuedCount = Number(batchResult?.queued_count || 0)

          if ((successCount > 0 || queuedCount > 0) && failedCount === 0) {
            const invFailures = collectInventoryFailures(batchResult)
            if (!silentSuccess) {
              toast({
                title: queuedCount > 0 ? "Verification Queued" : "Verification Saved",
                description:
                  queuedCount > 0
                    ? `Queued ${queuedCount} order${queuedCount > 1 ? "s" : ""}. Sync will continue automatically when online.`
                    : `Updated ${successCount} order${successCount > 1 ? "s" : ""}.${
                        invFailures.length
                          ? ` ${invFailures.length} product(s) failed to add to store inventory.`
                          : ""
                      }`,
                variant: invFailures.length ? "destructive" : "default",
              })
            }
            // Drop the "Saving..." banner immediately — the server work is done.
            setSaving(false)
            if (closeOnSuccess) {
              setInventoryFailures(invFailures)
              clearSubmissionBuffers()
              setRemovingRowIds(new Set())
              setScanInput("")
              setActiveViewTab("scan")
              setLastReconcileSummary(null)
              onOpenChange(false)
            } else {
              // Fast path: patch local state from the batch response — no refetch.
              finalizeAfterSuccessFast(batchResult, invFailures)
            }
            onVerificationSaved?.()
            return
          }

          if ((successCount > 0 || queuedCount > 0) && failedCount > 0) {
            const failedOrderIds = collectFailedOrderIdsFromBatchResult(batchResult)
            const invFailures = collectInventoryFailures(batchResult)
            toast({
              title: "Partially Saved",
              description: `Saved ${successCount} order(s), queued ${queuedCount} order(s), failed ${failedCount} order(s).`,
              variant: "destructive",
            })
            setSaving(false)
            void finalizeAfterSave({
              closeOnSuccess,
              inventoryFailuresList: invFailures,
              failedOrderIds,
              keepFailedRows: true,
            })
            onVerificationSaved?.()
            return
          }

          toast({
            title: "Save Failed",
            description: batchResult?.message || "Could not save verification.",
            variant: "destructive",
          })
          return
        }

        usedLegacyFallback = true
      } catch (error) {
        // If batch endpoint exists but fails, do not silently fallback.
        toast({
          title: "Save Failed",
          description: (error as Error).message || "Could not save verification.",
          variant: "destructive",
        })
        return
      }

      if (usedLegacyFallback) {
        for (const verification of verifications) {
          try {
            const response = await apiClient(`/api/transfer-orders/${verification.order_id}/verify`, {
              method: "POST",
              body: JSON.stringify({
                verification_session_id: `${verificationSessionId}-${verification.order_id}`,
                items: verification.items,
                scans: verification.scans,
              }),
            })
            const result = await response.json()
            if (!response.ok) {
              throw new Error(result?.message || "Failed to submit verification")
            }
            successCount += 1
          } catch (error) {
            failures.push({
              orderId: verification.order_id,
              message: (error as Error).message || "Submission failed",
            })
          }
        }
      }

      if (successCount > 0 && failures.length === 0) {
        if (!silentSuccess) {
          toast({
            title: "Verification Saved",
            description: `Updated ${successCount} order${successCount > 1 ? "s" : ""}.`,
          })
        }
        setSaving(false)
        void finalizeAfterSave({ closeOnSuccess, inventoryFailuresList: [] })
        onVerificationSaved?.()
        return
      }

      if (successCount > 0 && failures.length > 0) {
        const failedOrderIds = failures.map((failure) => failure.orderId).filter(Boolean)
        toast({
          title: "Partially Saved",
          description: `Saved ${successCount} order(s). Failed ${failures.length} order(s).`,
          variant: "destructive",
        })
        setSaving(false)
        void finalizeAfterSave({
          closeOnSuccess,
          inventoryFailuresList: [],
          failedOrderIds,
          keepFailedRows: true,
        })
        onVerificationSaved?.()
        return
      }

      toast({
        title: "Save Failed",
        description: failures[0]?.message || "Could not save verification.",
        variant: "destructive",
      })
    } finally {
      setSaving(false)
    }
  }

  const visibleScanRows = useMemo(
    () => (selectedOrderId ? scanRows.filter((row) => row.order_id === selectedOrderId) : scanRows),
    [scanRows, selectedOrderId],
  )
  const canSave = touchedOrderIds.length > 0

  const getItemPrice = (item: TransferItem): unknown => {
    const rawProduct = item.products as unknown
    const product = (Array.isArray(rawProduct) ? rawProduct[0] : rawProduct) as
      | (TransferItem["products"] & {
          sellingPrice?: number | string
          mrp?: number | string
          unit_price?: number | string
        })
      | undefined

    return (
      product?.selling_price ??
      product?.sellingPrice ??
      (item as unknown as { selling_price?: number | string }).selling_price ??
      (item as unknown as { sellingPrice?: number | string }).sellingPrice
    )
  }

  const formatPrice = (value: unknown) => {
    if (value === null || value === undefined || value === "") return "N/A"
    const numeric =
      typeof value === "string"
        ? Number(value.replace(/[^0-9.-]/g, ""))
        : Number(value)
    if (!Number.isFinite(numeric)) return "N/A"
    return `Rs ${numeric.toFixed(2)}`
  }

  const getOrderMissingQty = (orderId: string) => {
    const details = orderDetailsById[orderId]
    if (!details) {
      const order = orders.find((entry) => entry.id === orderId)
      return Number(order?.missing_qty_total ?? 0)
    }

    return details.items.reduce((missing, item) => {
      const edit = itemEditsByOrder[orderId]?.[item.id]
      const assigned = Number(item.assigned_qty || 0)
      const verified = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
      const damaged = Number(edit?.damaged_qty ?? item.damaged_qty ?? 0)
      const wrong = Number(edit?.wrong_store_qty ?? item.wrong_store_qty ?? 0)
      const processed = verified + damaged + wrong
      return missing + Math.max(0, assigned - processed)
    }, 0)
  }

  const getPendingQtyForBarcodeInOrder = (orderId: string, barcodeValue: string) => {
    const details = orderDetailsById[orderId]
    if (!details) return 0

    const normalizedBarcode = normalizeBarcode((barcodeValue || "").split(",")[0] || "")
    if (!normalizedBarcode) return 0

    return details.items.reduce((pending, item) => {
      const itemBarcodes = (item.products?.barcode || "")
        .split(",")
        .map((code) => normalizeBarcode(code))
        .filter(Boolean)
      if (!itemBarcodes.includes(normalizedBarcode)) {
        return pending
      }

      const edit = itemEditsByOrder[orderId]?.[item.id]
      const assigned = Number(item.assigned_qty || 0)
      const verified = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
      const damaged = Number(edit?.damaged_qty ?? item.damaged_qty ?? 0)
      const wrong = Number(edit?.wrong_store_qty ?? item.wrong_store_qty ?? 0)
      const processed = verified + damaged + wrong
      return pending + Math.max(0, assigned - processed)
    }, 0)
  }

  const selectableOrders = orders.filter((order) => getOrderMissingQty(order.id) > 0)

  const visibleOrderIds = useMemo(() => {
    if (selectedOrderId) return orderDetailsById[selectedOrderId] ? [selectedOrderId] : []
    return selectableOrders.map((order) => order.id).filter((id) => orderDetailsById[id])
  }, [selectedOrderId, selectableOrders, orderDetailsById])

  const summaryOrderIds = useMemo(() => {
    if (selectedOrderId) return [selectedOrderId]
    return sessionScopeOrderIds
  }, [selectedOrderId, sessionScopeOrderIds])

  const summary = useMemo(() => {
    let assigned = 0
    let verified = 0
    let verifiedTotal = 0
    let damaged = 0
    let wrong = 0

    summaryOrderIds.forEach((orderId) => {
      const details = orderDetailsById[orderId]
      if (details) {
        details.items.forEach((item) => {
          const edit = itemEditsByOrder[orderId]?.[item.id]
          const baseVerified = Number(item.verified_qty || 0)
          const currentVerified = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
          assigned += Number(item.assigned_qty || 0)
          // Session-only verified count: show only what was scanned/changed in this dialog session.
          verified += Math.max(0, currentVerified - baseVerified)
          verifiedTotal += currentVerified
          damaged += Number(edit?.damaged_qty ?? item.damaged_qty ?? 0)
          wrong += Number(edit?.wrong_store_qty ?? item.wrong_store_qty ?? 0)
        })
        return
      }
      // Fallback to list-endpoint aggregates when details haven't been lazy-loaded yet.
      const order = orders.find((entry) => entry.id === orderId)
      if (!order) return
      assigned += Number(order.assigned_qty_total || 0)
      verifiedTotal += Number(order.verified_qty_total || 0)
      damaged += Number(order.damaged_qty_total || 0)
      wrong += Number(order.wrong_store_qty_total || 0)
    })

    // Pending/Missing should represent true remaining stock, not just this-session scans.
    const missing = Math.max(0, assigned - verifiedTotal - damaged - wrong)
    // Order Summary badge shows session-only verified (resets to 0 on Save). The
    // cumulative total is preserved as `verifiedTotal` for any callers that
    // need it, but the visible badge stays focused on this session's work.
    return { assigned, verified, verifiedTotal, damaged, wrong, missing }
  }, [summaryOrderIds, orderDetailsById, itemEditsByOrder, orders])

  const historyOrdersWithVerifiedItems = useMemo(() => {
    return historyOrders
      .map((order) => {
        const verifiedItems = (order.items || [])
          .map((item) => ({ item, verifiedQty: Number(item.verified_qty || 0) }))
          .filter(({ verifiedQty }) => verifiedQty > 0)

        const verifiedTotal = verifiedItems.reduce((sum, row) => sum + row.verifiedQty, 0)
        const assignedTotal = Number(order.assigned_qty_total || 0)
        const damagedTotal = Number(order.damaged_qty_total || 0)
        const wrongStoreTotal = Number(order.wrong_store_qty_total || 0)
        const neededTotal = Math.max(0, assignedTotal - verifiedTotal - damagedTotal - wrongStoreTotal)

        return {
          orderId: order.id,
          verifiedItems,
          verifiedTotal,
          neededTotal,
        }
      })
      .filter((entry) => !!entry.orderId && entry.verifiedItems.length > 0)
  }, [historyOrders])

  const toggleHistoryOrderExpanded = (orderId: string) => {
    setExpandedHistoryOrderIds((prev) => ({ ...prev, [orderId]: !prev[orderId] }))
  }

  const formatHistoryTime = (iso: string) => {
    const date = new Date(iso)
    if (Number.isNaN(date.getTime())) return "N/A"
    return date.toLocaleString()
  }

  const getLastVerifiedTimeForItem = (orderId: string, itemId: string) => {
    const latest = scanLogs
      .filter((log) => log.order_id === orderId && log.transfer_item_id === itemId && log.event_type === "verified")
      .sort((a, b) => new Date(b.logged_at).getTime() - new Date(a.logged_at).getTime())[0]
    return latest?.logged_at || ""
  }

  const markVerifiedUnitDamaged = (orderId: string, item: TransferItem) => {
    const details = orderDetailsById[orderId]
    if (!details) return

    const edit = itemEditsByOrder[orderId]?.[item.id]
    const verifiedQty = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
    if (verifiedQty <= 0) {
      toast({
        title: "No Verified Qty",
        description: "No verified quantity is available to mark as damaged.",
        variant: "destructive",
      })
      return
    }

    setItemEditsByOrder((prev) => {
      const orderEdits = prev[orderId] || {}
      const current = orderEdits[item.id] || {
        verified_qty: Number(item.verified_qty || 0),
        damaged_qty: Number(item.damaged_qty || 0),
        wrong_store_qty: Number(item.wrong_store_qty || 0),
        damage_reason: "",
      }
      return {
        ...prev,
        [orderId]: {
          ...orderEdits,
          [item.id]: {
            ...current,
            verified_qty: Math.max(0, current.verified_qty - 1),
            damaged_qty: current.damaged_qty + 1,
            damage_reason: "Marked damaged from verification history",
          },
        },
      }
    })

    const barcode = (item.products?.barcode || "").split(",")[0]?.trim() || ""
    setScanLogs((prev) => [
      ...prev,
      {
        order_id: orderId,
        transfer_item_id: item.id,
        product_name: item.products?.name || item.product_id,
        selling_price: getItemPrice(item) as number | string | undefined,
        barcode,
        quantity: 1,
        entry_mode: "manual",
        event_type: "damaged",
        logged_at: new Date().toISOString(),
      },
    ])

    setTouchedOrderIds((prev) => (prev.includes(orderId) ? prev : [...prev, orderId]))
  }

  const markVerifiedUnitReturnToAdmin = (orderId: string, item: TransferItem) => {
    const details = orderDetailsById[orderId]
    if (!details) return

    const edit = itemEditsByOrder[orderId]?.[item.id]
    const verifiedQty = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
    if (verifiedQty <= 0) {
      toast({
        title: "No Verified Qty",
        description: "No verified quantity is available to return.",
        variant: "destructive",
      })
      return
    }

    setItemEditsByOrder((prev) => {
      const orderEdits = prev[orderId] || {}
      const current = orderEdits[item.id] || {
        verified_qty: Number(item.verified_qty || 0),
        damaged_qty: Number(item.damaged_qty || 0),
        wrong_store_qty: Number(item.wrong_store_qty || 0),
        damage_reason: "",
      }
      return {
        ...prev,
        [orderId]: {
          ...orderEdits,
          [item.id]: {
            ...current,
            verified_qty: Math.max(0, current.verified_qty - 1),
            wrong_store_qty: current.wrong_store_qty + 1,
          },
        },
      }
    })

    setTouchedOrderIds((prev) => (prev.includes(orderId) ? prev : [...prev, orderId]))
  }

  useEffect(() => {
    if (!selectedOrderId) return
    const isStillSelectable = selectableOrders.some((order) => order.id === selectedOrderId)
    if (!isStillSelectable) {
      setSelectedOrderId("")
    }
  }, [selectedOrderId, selectableOrders])

  useEffect(() => {
    if (!open || !guidedScanAll) return

    const activeOrders = selectableOrders.filter((order) => getOrderMissingQty(order.id) > 0)
    if (activeOrders.length === 0) {
      setGuidedScanAll(false)
      setSelectedOrderId("")
      return
    }

    if (!selectedOrderId || !activeOrders.some((order) => order.id === selectedOrderId)) {
      const firstActive = activeOrders[0]
      setSelectedOrderId(firstActive.id)
      void ensureOrderDetails(firstActive.id)
      return
    }

    const currentMissing = getOrderMissingQty(selectedOrderId)
    if (currentMissing > 0) return

    const currentIndex = activeOrders.findIndex((order) => order.id === selectedOrderId)
    const nextOrder = activeOrders[currentIndex + 1] || activeOrders[0]
    if (nextOrder && nextOrder.id !== selectedOrderId) {
      setSelectedOrderId(nextOrder.id)
      void ensureOrderDetails(nextOrder.id)
    }
  }, [open, guidedScanAll, selectedOrderId, selectableOrders, orderDetailsById, itemEditsByOrder])

  return (
    <>
      <Dialog open={open} onOpenChange={onOpenChange}>
        <DialogContent className="max-w-5xl max-h-[90vh] overflow-y-auto">
          <DialogHeader>
            <DialogTitle>Receive Assigned Products</DialogTitle>
            <DialogDescription>
              Scan products, review verification details, then click Save to update billing cart.
            </DialogDescription>
          </DialogHeader>

          {(() => {
            const selectedOrderPending = !!selectedOrderId && !orderDetailsById[selectedOrderId]
            const dialogBlockUI =
              !ordersInitialLoaded || !historyInitialLoaded || selectedOrderPending
            if (!dialogBlockUI) return null
            return (
              <div className="absolute inset-0 z-40 bg-white/85 backdrop-blur-sm flex items-center justify-center rounded-lg">
                <div className="flex flex-col items-center gap-3 text-center px-6 py-6 bg-white border rounded-xl shadow-xl">
                  <Loader2 className="h-8 w-8 animate-spin text-blue-600" />
                  <div>
                    <p className="font-semibold text-gray-900">Preparing verification dialog...</p>
                    <p className="text-xs text-muted-foreground mt-1">
                      {!ordersInitialLoaded
                        ? "Loading active orders"
                        : !historyInitialLoaded
                        ? "Loading verification history"
                        : "Loading selected order details"}
                    </p>
                  </div>
                </div>
              </div>
            )
          })()}

          {saving && (
            <div className="sticky top-0 z-30 -mx-6 -mt-2 mb-2 px-6 py-2 bg-gradient-to-r from-blue-500 via-indigo-500 to-blue-500 bg-[length:200%_100%] animate-[shimmer_2s_linear_infinite] text-white shadow-md">
              <div className="flex items-center justify-center gap-3 text-sm font-medium">
                <Loader2 className="h-4 w-4 animate-spin" />
                <span>Adding products to the store inventory...</span>
              </div>
              <style>{`@keyframes shimmer { 0% { background-position: 0% 0%; } 100% { background-position: 200% 0%; } }`}</style>
            </div>
          )}

          {!saving && refreshingAfterSave && (
            <div className="sticky top-0 z-20 -mx-6 -mt-2 mb-2 px-6 py-1.5 bg-slate-100 border-b text-slate-700">
              <div className="flex items-center justify-center gap-2 text-xs">
                <Loader2 className="h-3 w-3 animate-spin" />
                <span>Refreshing latest order state...</span>
              </div>
            </div>
          )}

          {inventoryFailures.length > 0 && (
            <div className="rounded-md border border-red-300 bg-red-50 p-3 text-sm text-red-800 space-y-1">
              <div className="font-semibold">Some products were not added to the store inventory:</div>
              <ul className="list-disc pl-5 space-y-0.5">
                {inventoryFailures.map((failure, idx) => (
                  <li key={`${failure.order_id}-${failure.barcode}-${idx}`}>
                    <span className="font-medium">{failure.product_name}</span>
                    {" "}(barcode {failure.barcode}, order {failure.order_id}) - {failure.message}
                  </li>
                ))}
              </ul>
            </div>
          )}

          {lastReconcileSummary && (
            <div
              className={`rounded-md border p-3 text-sm space-y-2 ${
                lastReconcileSummary.items_failed > 0
                  ? "border-red-300 bg-red-50 text-red-800"
                  : lastReconcileSummary.items_considered === 0
                  ? "border-slate-300 bg-slate-50 text-slate-700"
                  : "border-emerald-300 bg-emerald-50 text-emerald-800"
              }`}
            >
              <div className="flex items-center justify-between gap-2">
                <div className="font-semibold">
                  {lastReconcileSummary.items_considered === 0
                    ? "Nothing to reconcile"
                    : lastReconcileSummary.items_failed > 0
                    ? "Reconciled with failures"
                    : "Reconciliation complete"}
                </div>
                <button
                  type="button"
                  className="text-xs underline opacity-70 hover:opacity-100"
                  onClick={() => setLastReconcileSummary(null)}
                >
                  Dismiss
                </button>
              </div>
              <div className="text-xs opacity-80">
                Considered {lastReconcileSummary.items_considered}
                {" • "}Applied {lastReconcileSummary.items_applied}
                {" • "}Failed {lastReconcileSummary.items_failed}
                {" • "}Units pushed {lastReconcileSummary.delta_applied_total}
              </div>
              {lastReconcileSummary.items_considered === 0 ? (
                <div className="text-xs opacity-80">
                  Every verified item is already reflected in store inventory.
                </div>
              ) : (
                <ul className="list-disc pl-5 space-y-0.5">
                  {lastReconcileSummary.results.map((r, idx) => (
                    <li key={`${r.transfer_item_id || r.product_id || "row"}-${idx}`}>
                      <span className="font-medium">{r.product_name}</span>
                      {" "}— {r.success ? "+" : ""}{r.delta} unit{r.delta === 1 ? "" : "s"}
                      {" "}
                      <span className={r.success ? "text-emerald-700" : "text-red-700"}>
                        ({r.success ? "applied" : `failed${r.message ? `: ${r.message}` : ""}`})
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          <div className="space-y-4">
            <div className="space-y-2">
              <Label>Order Scope</Label>
              <Select
                value={selectedOrderId || AUTO_SCOPE}
                onValueChange={(value) => {
                  setGuidedScanAll(false)
                  setSelectedOrderId(value === AUTO_SCOPE ? "" : value)
                }}
              >
                <SelectTrigger>
                  <SelectValue placeholder={loadingOrders ? "Loading orders..." : "All Orders"} />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={AUTO_SCOPE}>All Orders</SelectItem>
                  {selectableOrders.map((order) => (
                    <SelectItem key={order.id} value={order.id}>
                      {order.id} • {order.status} • Missing {getOrderMissingQty(order.id)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <div className="flex items-center gap-2">
                <Button
                  type="button"
                  variant={guidedScanAll ? "secondary" : "outline"}
                  size="sm"
                  disabled={loadingOrders || selectableOrders.length === 0}
                  onClick={() => {
                    if (guidedScanAll) {
                      setGuidedScanAll(false)
                      return
                    }
                    setGuidedScanAll(true)
                    if (!selectedOrderId) {
                      const firstActive = selectableOrders[0]
                      if (firstActive) {
                        setSelectedOrderId(firstActive.id)
                        void ensureOrderDetails(firstActive.id)
                      }
                    }
                  }}
                >
                  {guidedScanAll ? "Stop Guided Scan" : "Scan All Orders (One by One)"}
                </Button>
                <span className="text-xs text-muted-foreground">
                  {guidedScanAll
                    ? selectedOrderId
                      ? `Guided mode active | Current order: ${selectedOrderId}`
                      : "Guided mode active | waiting for first active order"
                    : selectedOrderId
                      ? `Scanning order: ${selectedOrderId}`
                      : "Scanning all orders — barcode will auto-match the correct order."}
                </span>
              </div>
            </div>

            <Card>
              <CardHeader>
                <CardTitle className="text-base">Order Summary</CardTitle>
              </CardHeader>
              <CardContent className="grid grid-cols-2 md:grid-cols-5 gap-3">
                <Badge variant="secondary">Assigned: {summary.assigned}</Badge>
                <Badge variant="secondary">Verified: {summary.verified}</Badge>
                <Badge variant="secondary">Damaged: {summary.damaged}</Badge>
                <Badge variant="secondary">Wrong Store: {summary.wrong}</Badge>
                <Badge variant="secondary">Missing: {summary.missing}</Badge>
              </CardContent>
            </Card>

            <Tabs value={activeViewTab} onValueChange={(value) => setActiveViewTab(value as "scan" | "history")}>
              <TabsList className="grid w-full grid-cols-2">
                <TabsTrigger value="scan">Scan</TabsTrigger>
                <TabsTrigger value="history">History</TabsTrigger>
              </TabsList>

              <TabsContent value="scan" className="mt-3">
                <Card>
                  <CardHeader>
                    <CardTitle className="text-base">Scan / Enter Barcode</CardTitle>
                  </CardHeader>
                  <CardContent className="space-y-3">
                    <div className="flex gap-2 items-center">
                      <Input
                        ref={scanInputRef}
                        value={scanInput}
                        onChange={(e) => setScanInput(e.target.value)}
                        placeholder="Scan barcode or type manually"
                        disabled={loadingOrders || orders.length === 0}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            e.preventDefault()
                            handleBarcodeSubmit("scan")
                          }
                        }}
                      />
                      <Button type="button" variant="outline" disabled={loadingOrders || orders.length === 0 || scanningBarcode} onClick={() => handleBarcodeSubmit("manual")}>
                        {scanningBarcode ? <Loader2 className="h-4 w-4 animate-spin" /> : "Add"}
                      </Button>
                    </div>
                    <p className="text-xs text-muted-foreground">
                      Press Enter after scanner input. In auto mode, barcode is matched to the correct order.
                    </p>

                    <div className="border rounded-lg p-3 min-h-[180px] space-y-2 bg-slate-50/60">
                      {visibleScanRows.length === 0 ? (
                        <div className="h-full flex items-center justify-center text-sm text-muted-foreground">
                          No scanned products yet.
                        </div>
                      ) : (
                        visibleScanRows.map((row) => (
                          <div
                            key={row.id}
                            className={`bg-white border rounded-md p-2 flex items-center justify-between gap-3 transition-all duration-300 ease-out ${
                              removingRowIds.has(row.id)
                                ? "opacity-0 -translate-x-6 scale-95"
                                : "opacity-100 translate-x-0 scale-100"
                            }`}
                          >
                            <div className="flex items-center gap-3 min-w-0">
                              <ScanLine className={`h-4 w-4 ${row.status === "pending" ? "animate-pulse text-blue-600" : "text-slate-700"}`} />
                              <div className="min-w-0">
                                <p className="text-sm font-medium truncate">{row.product_name}</p>
                                <p className="text-xs text-muted-foreground truncate">{row.barcode}</p>
                                <p className="text-xs text-muted-foreground">Selling Price: {formatPrice(row.selling_price)}</p>
                                <p className="text-xs text-muted-foreground">
                                  Pending: {getPendingQtyForBarcodeInOrder(row.order_id, row.barcode)}
                                </p>
                                <p className="text-[11px] text-muted-foreground">Order: {row.order_id}</p>
                              </div>
                            </div>
                            <div className="flex items-center gap-2 shrink-0">
                              <Badge variant="outline">Qty {row.quantity}</Badge>
                              {getStatusBadge(row.status)}
                              {row.status !== "damaged" && (
                                <DropdownMenu>
                                  <DropdownMenuTrigger asChild>
                                    <Button variant="ghost" size="icon" className="h-8 w-8">
                                      <MoreVertical className="h-4 w-4" />
                                    </Button>
                                  </DropdownMenuTrigger>
                                  <DropdownMenuContent align="end">
                                    <DropdownMenuItem onClick={() => openDamagedConfirm(row.id)}>
                                      Damaged Product
                                    </DropdownMenuItem>
                                  </DropdownMenuContent>
                                </DropdownMenu>
                              )}
                            </div>
                          </div>
                        ))
                      )}
                    </div>
                  </CardContent>
                </Card>
              </TabsContent>
              <TabsContent value="history" className="mt-3">
                <Card>
                  <CardHeader>
                    <CardTitle className="text-base">Verification History</CardTitle>
                  </CardHeader>
                  <CardContent className="space-y-2">
                    {loadingHistory ? (
                      <div className="text-sm text-muted-foreground">Loading verification history...</div>
                    ) : historyOrdersWithVerifiedItems.length === 0 ? (
                      <div className="text-sm text-muted-foreground">No verification history yet.</div>
                    ) : (
                      historyOrdersWithVerifiedItems.map(({ orderId, verifiedItems, verifiedTotal, neededTotal }) => {
                        const isExpanded = !!expandedHistoryOrderIds[orderId]
                        return (
                          <div key={orderId} className="border rounded-md bg-slate-50/50">
                            <button
                              type="button"
                              onClick={() => toggleHistoryOrderExpanded(orderId)}
                              className="w-full p-3 flex items-center justify-between text-left"
                            >
                              <span className="font-medium text-sm inline-flex items-center gap-2">
                                {isExpanded ? <ChevronDown className="h-4 w-4" /> : <ChevronRight className="h-4 w-4" />}
                                Order: {orderId}
                              </span>
                              <span className="text-xs text-muted-foreground">Verified: {verifiedTotal} | Needed: {neededTotal}</span>
                            </button>
                            {isExpanded && (
                              <div className="px-3 pb-3 space-y-2">
                                {verifiedItems.map(({ item, verifiedQty }) => {
                                  const barcode = (item.products?.barcode || "").split(",")[0]?.trim() || "N/A"
                                  const lastVerified = item.last_verified_at || getLastVerifiedTimeForItem(orderId, item.id)
                                  return (
                                    <div key={item.id} className="bg-white border rounded-md p-2">
                                      <div className="min-w-0">
                                        <p className="text-sm font-medium truncate">{item.products?.name || item.product_id}</p>
                                        <p className="text-xs text-muted-foreground">Price: {formatPrice(getItemPrice(item))} | Barcode: {barcode}</p>
                                        <p className="text-xs text-muted-foreground">
                                          Verified Qty: {verifiedQty} | Last Verified: {lastVerified ? formatHistoryTime(lastVerified) : "N/A"}
                                        </p>
                                      </div>
                                    </div>
                                  )
                                })}
                              </div>
                            )}
                          </div>
                        )
                      })
                    )}
                  </CardContent>
                </Card>
              </TabsContent>
            </Tabs>

            {visibleOrderIds.map((orderId) => {
              const details = orderDetailsById[orderId]
              if (!details) return null
              return (
                <Card key={orderId}>
                  <CardHeader>
                    <CardTitle className="text-base">Assigned Items (Order: {orderId})</CardTitle>
                  </CardHeader>
                  <CardContent className="space-y-2">
                    {[...details.items]
                      .sort((a, b) => {
                        const editA = itemEditsByOrder[orderId]?.[a.id]
                        const editB = itemEditsByOrder[orderId]?.[b.id]
                        const pendingA = Math.max(
                          0,
                          Number(a.assigned_qty || 0)
                            - Number(editA?.verified_qty ?? a.verified_qty ?? 0)
                            - Number(editA?.damaged_qty ?? a.damaged_qty ?? 0)
                            - Number(editA?.wrong_store_qty ?? a.wrong_store_qty ?? 0),
                        )
                        const pendingB = Math.max(
                          0,
                          Number(b.assigned_qty || 0)
                            - Number(editB?.verified_qty ?? b.verified_qty ?? 0)
                            - Number(editB?.damaged_qty ?? b.damaged_qty ?? 0)
                            - Number(editB?.wrong_store_qty ?? b.wrong_store_qty ?? 0),
                        )
                        // Pending (unverified) items first; among pending, larger pending qty first.
                        // Complete items (pending === 0) sink to the bottom.
                        if ((pendingA > 0) !== (pendingB > 0)) return pendingA > 0 ? -1 : 1
                        return pendingB - pendingA
                      })
                      .map((item) => {
                        const edit = itemEditsByOrder[orderId]?.[item.id]
                        const assignedQty = Number(item.assigned_qty || 0)
                        const totalVerifiedQty = Number(edit?.verified_qty ?? item.verified_qty ?? 0)
                        const totalDamagedQty = Number(edit?.damaged_qty ?? item.damaged_qty ?? 0)
                        const totalWrongQty = Number(edit?.wrong_store_qty ?? item.wrong_store_qty ?? 0)
                        const sessionVerified = Math.max(0, totalVerifiedQty - Number(item.verified_qty || 0))
                        const sessionDamaged = Math.max(0, totalDamagedQty - Number(item.damaged_qty || 0))
                        const pendingQty = Math.max(0, assignedQty - totalVerifiedQty - totalDamagedQty - totalWrongQty)
                        const isComplete = pendingQty === 0 && assignedQty > 0
                        return (
                          <div
                            key={item.id}
                            className={`border rounded-lg p-2 text-sm flex items-center justify-between ${
                              isComplete ? "bg-emerald-50/60 border-emerald-200" : ""
                            }`}
                          >
                            <div>
                              <div className="flex items-center gap-2">
                                <p className="font-medium">{item.products?.name || item.product_id}</p>
                                {isComplete && (
                                  <Badge variant="outline" className="border-emerald-300 text-emerald-700 bg-white">
                                    ✓ Complete
                                  </Badge>
                                )}
                              </div>
                              <p className="text-xs text-muted-foreground">Barcode: {item.products?.barcode || "N/A"}</p>
                              <p className="text-xs text-muted-foreground">
                                Price: {formatPrice(getItemPrice(item))}
                              </p>
                            </div>
                            <div className="text-xs text-right space-y-0.5">
                              <p>Assigned: {assignedQty}</p>
                              <p>
                                Verified: {totalVerifiedQty}
                                {sessionVerified > 0 && (
                                  <span className="ml-1 text-emerald-700">(+{sessionVerified})</span>
                                )}
                              </p>
                              <p>
                                Damaged: {totalDamagedQty}
                                {sessionDamaged > 0 && (
                                  <span className="ml-1 text-amber-700">(+{sessionDamaged})</span>
                                )}
                              </p>
                              <p className={pendingQty > 0 ? "text-slate-700" : "text-emerald-700"}>
                                Pending: {pendingQty}
                              </p>
                            </div>
                          </div>
                        )
                      })}
                  </CardContent>
                </Card>
              )
            })}
          </div>

          <DialogFooter className="sticky bottom-0 z-20 border-t bg-background pt-3">
            <p className="text-xs text-muted-foreground mr-auto">
              {saving ? "Saving verification..." : canSave ? "Click Save to apply verification and refresh billing cart." : "Scan a product to start verification."}
            </p>
            <Button
              variant="outline"
              onClick={handleReconcileInventory}
              disabled={saving || reconciling}
              title="Re-apply any verified items that haven't made it into store inventory yet."
            >
              {reconciling ? (
                <span className="inline-flex items-center gap-2">
                  <Loader2 className="h-4 w-4 animate-spin" />
                  Reconciling...
                </span>
              ) : (
                "Reconcile Inventory"
              )}
            </Button>
            <Button variant="outline" onClick={() => onOpenChange(false)}>
              Close
            </Button>
            <Button onClick={() => handleSubmit({ closeOnSuccess: false })} disabled={saving || !canSave}>
              {saving ? (
                <span className="inline-flex items-center gap-2">
                  <Loader2 className="h-4 w-4 animate-spin" />
                  Saving...
                </span>
              ) : (
                "Save"
              )}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={!!confirmDamagedRowId} onOpenChange={(nextOpen) => !nextOpen && setConfirmDamagedRowId(null)}>
        <DialogContent className="max-w-sm">
          <DialogHeader>
            <DialogTitle>Confirm Damaged Product</DialogTitle>
            <DialogDescription>Are you sure this product unit is damaged?</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConfirmDamagedRowId(null)}>
              No
            </Button>
            <Button variant="destructive" onClick={confirmDamagedProduct}>
              Yes
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <AlertDialog
        open={!!scanErrorDialog}
        onOpenChange={(nextOpen) => {
          if (!nextOpen) {
            setScanErrorDialog(null)
            setTimeout(() => scanInputRef.current?.focus(), 80)
          }
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{scanErrorDialog?.title || "Scan Error"}</AlertDialogTitle>
            <AlertDialogDescription>{scanErrorDialog?.description || "Unable to process this barcode."}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogAction
              onClick={() => {
                setScanErrorDialog(null)
                setTimeout(() => scanInputRef.current?.focus(), 80)
              }}
            >
              OK
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

