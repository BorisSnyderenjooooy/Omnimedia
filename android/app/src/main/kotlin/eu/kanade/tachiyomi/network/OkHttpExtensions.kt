@file:JvmName("OkHttpExtensionsKt")
package eu.kanade.tachiyomi.network

import kotlinx.coroutines.suspendCancellableCoroutine
import okhttp3.Call
import okhttp3.Callback
import okhttp3.Response
import rx.Observable
import rx.Producer
import rx.Subscription
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

fun Call.asObservable(): Observable<Response> {
    return Observable.unsafeCreate { subscriber ->
        val call = clone()
        val requestArbiter = object : AtomicBoolean(), Producer, Subscription {
            override fun request(n: Long) {
                if (n == 0L || !compareAndSet(false, true)) return
                try {
                    val response = call.execute()
                    if (!subscriber.isUnsubscribed) {
                        subscriber.onNext(response)
                        subscriber.onCompleted()
                    }
                } catch (e: Throwable) {
                    if (!subscriber.isUnsubscribed) subscriber.onError(e)
                }
            }
            override fun unsubscribe() { call.cancel() }
            override fun isUnsubscribed(): Boolean = call.isCanceled()
        }
        subscriber.add(requestArbiter)
        subscriber.setProducer(requestArbiter)
    }
}

fun Call.asObservableSuccess(): Observable<Response> {
    return asObservable().doOnNext { response ->
        if (!response.isSuccessful) {
            response.close()
            throw HttpException(response.code)
        }
    }
}

suspend fun Call.await(): Response = suspendCancellableCoroutine { cont ->
    enqueue(object : Callback {
        override fun onResponse(call: Call, response: Response) {
            if (!cont.isCompleted) cont.resume(response)
        }
        override fun onFailure(call: Call, e: IOException) {
            if (!cont.isCancelled && !cont.isCompleted) cont.resumeWithException(e)
        }
    })
    cont.invokeOnCancellation {
        try { cancel() } catch (_: Throwable) {}
    }
}

suspend fun Call.awaitSuccess(): Response {
    val resp = await()
    if (!resp.isSuccessful) {
        resp.close()
        throw HttpException(resp.code)
    }
    return resp
}

class HttpException(val code: Int) : IllegalStateException("HTTP error $code")
